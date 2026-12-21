//! Proposed workstream card rendering and pure formatting helpers for the Home screen.

use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::wire::ApiErrorCode;
use armageddon_proto::local_api::workstreams::{
    Priority, WorkstreamHead, WorkstreamProposal, WorkstreamState as ProtoWorkstreamState,
};
use gpui::{
    App, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::Timestamp;

use super::HomeView;
use crate::agents::words::visible;
use crate::api::{client::CallError, words::call_error};
use crate::identity::source_display_name;
use crate::model::WorkstreamState;
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, FieldLook, StyledExt as _, button, icon,
    state_glyph, text,
};

pub(crate) const PRIORITY_OPTIONS: [&str; 4] = ["Urgent", "High", "Normal", "Low"];

pub(crate) fn priority_index(priority: Priority) -> usize {
    match priority {
        Priority::Urgent => 0,
        Priority::High => 1,
        Priority::Normal => 2,
        Priority::Low => 3,
    }
}

pub(crate) fn priority_from_index(index: usize) -> Priority {
    match index {
        0 => Priority::Urgent,
        1 => Priority::High,
        2 => Priority::Normal,
        _ => Priority::Low,
    }
}

pub(crate) fn workstream_state(ws: &WorkstreamHead) -> WorkstreamState {
    if ws.needs_you > 0 {
        return WorkstreamState::NeedsYou;
    }
    match ws.state {
        ProtoWorkstreamState::Doing => WorkstreamState::Working,
        ProtoWorkstreamState::Waiting => WorkstreamState::Waiting,
        ProtoWorkstreamState::Next => WorkstreamState::Next,
        ProtoWorkstreamState::Done | ProtoWorkstreamState::Archived => WorkstreamState::Done,
    }
}

pub(crate) fn current_home_dir() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| !h.is_empty())
}

/// Shortens `folder` for display by replacing a leading `$HOME` path component with `~`, while
/// leaving the canonical path in state untouched.
pub(crate) fn display_folder_path(folder: &str, home: Option<&str>) -> String {
    if let Some(home) = home {
        let trimmed = home.trim_end_matches('/');
        if !trimmed.is_empty() {
            if folder == trimmed {
                return "~".to_owned();
            }
            if let Some(rest) = folder.strip_prefix(trimmed)
                && rest.starts_with('/')
            {
                return visible(&format!("~{rest}"));
            }
        }
    }
    visible(folder)
}

/// Up to `limit` distinct bridge IDs from `events`, preserving first-seen order.
pub(crate) fn distinct_sources(events: &[FoundEvent], limit: usize) -> Vec<&str> {
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    for ev in events {
        let id = ev.bridge.as_str();
        if !out.contains(&id) {
            out.push(id);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Comma-separated distinct source display names for a disclosure hint (e.g. `"Slack, Sentry"`).
pub(crate) fn source_names_hint(events: &[FoundEvent]) -> Option<String> {
    let sources = distinct_sources(events, usize::MAX);
    if sources.is_empty() {
        return None;
    }
    let names: Vec<String> = sources
        .into_iter()
        .map(|s| visible(&source_display_name(s)))
        .collect();
    Some(names.join(", "))
}

fn collapse_visible(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    visible(&collapsed)
}

/// Single-line safe snippet for an event preview row: prefers title, then text, then subject title,
/// falling back to the event kind. Collapses newlines/whitespace and escapes unsafe characters.
pub(crate) fn event_snippet(ev: &FoundEvent) -> String {
    let candidates = [
        ev.event.title.as_deref(),
        ev.event.text.as_ref().map(|t| t.as_str()),
        ev.event.subject_title.as_deref(),
    ];
    for raw in candidates.into_iter().flatten() {
        let cleaned = collapse_visible(raw);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    collapse_visible(ev.event.kind.as_str())
}

/// Actor display name for an event row, falling back to the source's display name.
pub(crate) fn event_actor_label(ev: &FoundEvent) -> String {
    if let Some(actor) = &ev.event.actor {
        if let Some(display) = actor
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return collapse_visible(display);
        }
        let name = actor.name.trim();
        if !name.is_empty() {
            return collapse_visible(name);
        }
    }
    visible(&source_display_name(ev.bridge.as_str()))
}

/// Formats a proposal action (`approve`, `merge`, `discard`) failure for inline display on the
/// Home card, surfacing structured field validation problems and actionable client/conflict
/// messages while keeping internal/transport failures mapped through `call_error`.
pub(super) fn format_proposal_error(error: &CallError, folders: &[String]) -> String {
    if let CallError::Api(api) = error {
        if !api.details.problems.is_empty() {
            return api
                .details
                .problems
                .iter()
                .map(|p| {
                    if let Some(idx) = p
                        .path
                        .strip_prefix("folders[")
                        .and_then(|rest| rest.strip_suffix(']'))
                        .and_then(|idx| idx.parse::<usize>().ok())
                    {
                        if let Some(f) = folders.get(idx) {
                            format!("Write folder {:?}: {}", visible(f), visible(&p.message))
                        } else {
                            format!("Write folder: {}", visible(&p.message))
                        }
                    } else {
                        match p.path.as_str() {
                            "folders" => format!("Write folders: {}", visible(&p.message)),
                            "title" => format!("Title: {}", visible(&p.message)),
                            "goal" => format!("Goal: {}", visible(&p.message)),
                            _ => format!("{}: {}", visible(&p.path), visible(&p.message)),
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join("; ");
        }
        if matches!(
            api.code,
            ApiErrorCode::InvalidParams
                | ApiErrorCode::Conflict
                | ApiErrorCode::NotFound
                | ApiErrorCode::InvalidSettings
        ) && !api.message.trim().is_empty()
        {
            return visible(api.message.trim());
        }
    }
    call_error(error).to_string()
}

pub(super) struct ProposalCardProps<'a> {
    pub proposal: &'a WorkstreamProposal,
    pub first: bool,
    pub title: &'a str,
    pub title_input: Entity<InputState>,
    pub priority: Priority,
    pub priority_focus: FocusHandle,
    pub folders: &'a [String],
    pub new_folder_input: Entity<InputState>,
    pub events_focus: FocusHandle,
    pub expanded: bool,
    pub editing: bool,
    pub merging: bool,
    pub busy: bool,
    pub queued: bool,
    pub error: Option<&'a str>,
    pub workstreams: &'a [WorkstreamHead],
    pub now: Timestamp,
    pub home_dir: Option<&'a str>,
}

/// Quiet priority word rendered in rows (merge picker, attention list) when non-Normal.
pub(super) fn quiet_row_priority(
    priority: Priority,
    include_low: bool,
    cx: &App,
) -> Option<gpui::Div> {
    let states = States::current(cx);
    let muted = cx.theme().muted_foreground;
    let subtle = states.foreground_subtle.0;
    match priority {
        Priority::Urgent => Some(text(12., 500, states.failed.foreground.0, "Urgent").flex_none()),
        Priority::High => Some(text(12., 400, muted, "High").flex_none()),
        Priority::Low if include_low => Some(text(12., 400, subtle, "Low").flex_none()),
        Priority::Normal | Priority::Low => None,
    }
}

pub(super) fn render_proposal_card(
    props: ProposalCardProps<'_>,
    window: &mut Window,
    cx: &mut Context<HomeView>,
) -> gpui::Div {
    let p = props.proposal;
    let pid = p.id.clone();
    let pid_str = p.id.to_string();
    let theme = cx.theme();
    let states = States::current(cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let subtle = states.foreground_subtle.0;
    let surface = states.surface.0;
    let border_subtle = states.border_subtle.0;
    let border = theme.border;
    let card_bg = theme.background;
    let accent = theme.accent;
    let list_hover = theme.list_hover;
    let inset_bg = gpui::white();

    let shown_title = if props.title.trim().is_empty() {
        p.title.as_str()
    } else {
        props.title
    };
    let compact = !props.first
        && !props.expanded
        && !props.editing
        && !props.merging
        && props.error.is_none();
    let priority = PRIORITY_OPTIONS[priority_index(props.priority)];
    let tz = jiff::tz::TimeZone::system();
    let age = crate::clock::when(p.updated_at.into(), props.now, &tz);
    let pid_title = pid.clone();
    let header =
        h_flex()
            .w_full()
            .gap(px(12.))
            .items_start()
            .child(
                div()
                    .id(SharedString::from(format!("home-title-{pid_str}")))
                    .debug_selector({
                        let id = pid_str.clone();
                        move || format!("home-title-{id}")
                    })
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .child(text(
                        if compact { 15. } else { 17. },
                        600,
                        fg,
                        visible(shown_title),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_edit(&pid_title, window, cx)
                    })),
            )
            .when(!compact, |s| {
                s.child(text(12., 400, subtle, format!("Categorizer · {age}")).tabular())
            });
    let goal = p.goal.as_deref().map(str::trim).filter(|g| !g.is_empty());
    let why = p.why.trim();
    let reasoning = (!compact).then(|| {
        v_flex()
            .w_full()
            .gap(px(4.))
            .when_some(goal, |s, g| {
                s.child(text(14., 400, theme.secondary_foreground, visible(g)))
            })
            .when(!why.is_empty() && Some(why) != goal, |s| {
                s.child(text(13., 400, muted, visible(why)))
            })
    });
    let view_folders = (!props.editing && (!compact || !props.folders.is_empty())).then(|| {
        h_flex()
            .flex_wrap()
            .gap(px(6.))
            .child(text(13., 400, muted, format!("{priority} priority")))
            .when(!props.folders.is_empty(), |r| {
                r.child(text(13., 400, muted, "· writes in"))
            })
            .children(props.folders.iter().map(|folder| {
                text(12., 400, fg, display_folder_path(folder, props.home_dir))
                    .mono()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(states.code_background.0)
            }))
    });

    let events_section = (p.event_count > 0 || !p.events.is_empty()).then(|| {
        let pid_events = pid.clone();
        let label = format!(
            "{} event{}",
            p.event_count,
            if p.event_count == 1 { "" } else { "s" }
        );
        let sources = distinct_sources(&p.events, 3);
        let hint = source_names_hint(&p.events);
        let toggle = h_flex()
            .id(SharedString::from(format!("home-events-{pid_str}")))
            .track_focus(&props.events_focus)
            .focus_ring(cx)
            .rounded(px(5.))
            .gap(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(theme.accent))
            .when(compact, |s| {
                s.children(sources.iter().map(|b| ui::source_badge(b, 18., cx)))
            })
            .child(text(13., 400, muted, label))
            .when(compact && props.folders.is_empty(), |s| {
                s.child(text(13., 400, muted, format!("· {priority} priority")))
            })
            .when(!compact && !props.expanded, |s| {
                s.when_some(hint, |s, names| s.child(text(12., 400, subtle, names)))
            })
            .child(icon(
                if props.expanded {
                    "chevron-up"
                } else {
                    "chevron-down"
                },
                12,
                muted,
            ))
            .debug_selector({
                let id = pid_str.clone();
                move || format!("home-events-toggle-{id}")
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_events(&pid_events, cx)));
        let mut box_el = v_flex().w_full().gap(px(8.)).child(h_flex().child(toggle));
        if props.expanded {
            let mut list = v_flex()
                .w_full()
                .rounded(px(8.))
                .bg(surface)
                .overflow_hidden()
                .border_1()
                .border_color(border)
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-events-list-{id}")
                });
            if p.events.is_empty() {
                list = list.child(div().px(px(12.)).py(px(9.)).child(text(
                    12.,
                    400,
                    subtle,
                    "No event previews included.",
                )));
            } else {
                for (idx, ev) in p.events.iter().enumerate() {
                    let at = crate::clock::when(ev.event.occurred_at.into(), props.now, &tz);
                    let display = crate::events::display::EventDisplay::from_found(ev);
                    let body: gpui::AnyElement =
                        if display.context.is_some() || !display.commits.is_empty() {
                            crate::events::display::render_event_display(
                                &display,
                                &format!("home-{pid_str}-{idx}"),
                                true,
                                cx,
                            )
                        } else {
                            let actor = event_actor_label(ev);
                            let location = ev
                                .event
                                .location
                                .as_ref()
                                .map(|l| l.label.trim())
                                .filter(|s| !s.is_empty())
                                .map(collapse_visible);
                            let preview = if ev.event.deleted {
                                "Deleted".to_owned()
                            } else {
                                let snippet = event_snippet(ev);
                                if ev.event.actor.is_none() {
                                    snippet
                                } else if let Some(place) = location {
                                    format!("{actor} in {place}: {snippet}")
                                } else {
                                    format!("{actor}: {snippet}")
                                }
                            };
                            text(13., 400, fg, preview)
                                .line_height(px(22.))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .into_any_element()
                        };
                    let row = h_flex()
                        .w_full()
                        .items_start()
                        .px(px(12.))
                        .py(px(10.))
                        .gap(px(10.))
                        .when(idx > 0, |el| el.border_t_1().border_color(border_subtle))
                        .child(ui::source_badge(ev.bridge.as_str(), 22., cx))
                        .child(body)
                        .child(
                            text(12., 400, subtle, at)
                                .line_height(px(22.))
                                .tabular()
                                .flex_none(),
                        );
                    list = list.child(row);
                }
            }
            box_el = box_el.child(list);
        }
        box_el
    });

    // 5. On-demand inline customize drawer (only when editing == true).
    let edit_drawer = props.editing.then(|| {
        let this_weak = cx.weak_entity();
        let pid_prio = pid.clone();
        let pid_add = pid.clone();
        let busy = props.busy;

        let title_section = v_flex()
            .w_full()
            .gap(px(5.))
            .child(text(12., 500, muted, "Title"))
            .child(
                ui::text_field(
                    &props.title_input,
                    false,
                    FieldLook {
                        disabled: busy,
                        ..Default::default()
                    },
                    None,
                    None,
                    window,
                    cx,
                )
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-edit-title-{id}")
                }),
            );

        let priority_section = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(text(12., 500, muted, "Priority"))
            .child(
                ui::segmented(
                    SharedString::from(format!("home-priority-{pid_str}")),
                    &PRIORITY_OPTIONS,
                    priority_index(props.priority),
                    &props.priority_focus,
                    move |idx, _, cx| {
                        let _ = this_weak.update(cx, |this, cx| {
                            this.set_priority(&pid_prio, priority_from_index(idx), cx);
                        });
                    },
                    window,
                    cx,
                )
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-edit-priority-{id}")
                }),
            );

        let mut folders_section =
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(text(12., 500, muted, "Write folders"));

        if !props.folders.is_empty() {
            let mut chips = h_flex().flex_wrap().gap(px(6.));
            for (idx, folder) in props.folders.iter().enumerate() {
                let pid_rm = pid.clone();
                chips = chips.child(
                    h_flex()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(surface)
                        .gap(px(5.))
                        .items_center()
                        .child(icon("folder", 12, subtle))
                        .child(
                            div()
                                .mono()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(fg)
                                .child(display_folder_path(folder, props.home_dir)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "home-rm-folder-{pid_str}-{idx}"
                                )))
                                .p(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(accent))
                                .child(icon("x", 12, muted))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_folder(&pid_rm, idx, cx);
                                })),
                        ),
                );
            }
            folders_section = folders_section.child(chips);
        }

        let add_row = h_flex()
            .w_full()
            .gap(px(8.))
            .items_center()
            .child(
                div().flex_1().min_w_0().child(
                    ui::text_field(
                        &props.new_folder_input,
                        true,
                        FieldLook {
                            disabled: busy,
                            ..Default::default()
                        },
                        Some(icon("folder", 14, subtle).into_any_element()),
                        None,
                        window,
                        cx,
                    )
                    .debug_selector({
                        let id = pid_str.clone();
                        move || format!("home-edit-folder-{id}")
                    }),
                ),
            )
            .child(
                button(
                    SharedString::from(format!("home-add-folder-{pid_str}")),
                    "Add",
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    if busy {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.add_folder(&pid_add, window, cx);
                })),
            );
        folders_section = folders_section.child(add_row);

        v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(inset_bg)
            .p(px(14.))
            .gap(px(12.))
            .border_1()
            .border_color(border_subtle)
            .debug_selector({
                let id = pid_str.clone();
                move || format!("home-edit-drawer-{id}")
            })
            .child(title_section)
            .child(priority_section)
            .child(folders_section)
    });

    // 6. Inline merge picker (only when merging == true and targets exist).
    let merge_picker = (props.merging && !props.workstreams.is_empty()).then(|| {
        let pid_close = pid.clone();
        let mut picker = v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(inset_bg)
            .overflow_hidden()
            .border_1()
            .border_color(border_subtle)
            .debug_selector({
                let id = pid_str.clone();
                move || format!("home-merge-picker-{id}")
            })
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.))
                    .py(px(8.))
                    .justify_between()
                    .items_center()
                    .child(text(12., 500, subtle, "Merge into workstream"))
                    .child(
                        div()
                            .id(SharedString::from(format!("home-merge-close-{pid_str}")))
                            .p(px(2.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(accent))
                            .child(icon("x", 12, subtle))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_merge(&pid_close, cx);
                            })),
                    ),
            );

        for ws in props.workstreams {
            let pid_m = pid.clone();
            let wsid = ws.id.clone();
            let priority_word = quiet_row_priority(ws.priority, true, cx);
            picker = picker.child(
                h_flex()
                    .id(SharedString::from(format!(
                        "home-merge-target-{pid_str}-{}",
                        ws.id
                    )))
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .gap(px(10.))
                    .items_center()
                    .border_t_1()
                    .border_color(border_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(list_hover))
                    .child(state_glyph(workstream_state(ws), cx))
                    .child(text(13., 500, fg, visible(&ws.title)).truncate().min_w_0())
                    .children(priority_word)
                    .child(div().flex_1())
                    .child(icon("arrow-right", 14, subtle))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.merge(pid_m.clone(), wsid.clone(), cx);
                    })),
            );
        }
        picker
    });

    // 7. Inline error.
    let error_el = props.error.map(|err| ui::field_problem(err.to_owned(), cx));

    let body = v_flex()
        .min_w_0()
        .when(compact, |el| el.flex_1())
        .when(!compact, |el| el.w_full())
        .gap(px(8.))
        .child(header)
        .children(reasoning)
        .children(view_folders)
        .children(events_section)
        .children(edit_drawer)
        .children(merge_picker)
        .children(error_el);

    // Footer action bar.
    let busy = props.busy;
    let quiet_state = if busy {
        ButtonState::Disabled
    } else {
        ButtonState::Ready
    };
    let pid_discard = pid.clone();
    let pid_merge = pid.clone();
    let pid_edit = pid.clone();
    let proposal_for_approve = p.clone();

    let footer = h_flex()
        .when(!compact, |el| el.w_full())
        .flex_wrap()
        .gap(px(8.))
        .child(
            div()
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-btn-approve-{id}")
                })
                .child(
                    button(
                        SharedString::from(format!("home-approve-{pid_str}")),
                        "Approve",
                        if props.first {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                        ButtonHeight::Main,
                        if busy {
                            ButtonState::Busy
                        } else {
                            ButtonState::Ready
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.approve(&proposal_for_approve, cx);
                    })),
                ),
        )
        .child(
            div()
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-btn-edit-{id}")
                })
                .child(
                    button(
                        SharedString::from(format!("home-edit-{pid_str}")),
                        if props.editing { "Done" } else { "Edit" },
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        quiet_state,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_edit(&pid_edit, window, cx);
                    })),
                ),
        )
        .when(!props.workstreams.is_empty(), |row| {
            row.child(
                div()
                    .debug_selector({
                        let id = pid_str.clone();
                        move || format!("home-btn-merge-{id}")
                    })
                    .child(
                        button(
                            SharedString::from(format!("home-merge-{pid_str}")),
                            "Merge into…",
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            quiet_state,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_merge(&pid_merge, cx);
                        })),
                    ),
            )
        })
        .when(!compact, |el| el.child(div().flex_1()))
        .child(
            div()
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-btn-discard-{id}")
                })
                .child(
                    button(
                        SharedString::from(format!("home-discard-{pid_str}")),
                        "Discard",
                        ButtonKind::Plain,
                        ButtonHeight::Regular,
                        quiet_state,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.discard(pid_discard.clone(), cx);
                    })),
                ),
        );
    let footer = if props.queued {
        let undo_id = pid.clone();
        h_flex()
            .gap(px(8.))
            .flex_wrap()
            .child(text(13., 500, muted, "Creating workstream…"))
            .child(
                button(
                    SharedString::from(format!("home-undo-{pid_str}")),
                    "Undo",
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-btn-undo-{id}")
                })
                .on_click(
                    cx.listener(move |this, _, _, cx| this.finish_approval(&undo_id, false, cx)),
                ),
            )
            .child(
                button(
                    SharedString::from(format!("home-create-{pid_str}")),
                    "Create now",
                    ButtonKind::Plain,
                    ButtonHeight::Regular,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector({
                    let id = pid_str.clone();
                    move || format!("home-btn-create-{id}")
                })
                .on_click(cx.listener(move |this, _, _, cx| this.finish_approval(&pid, true, cx))),
            )
    } else {
        footer
    };
    div()
        .flex()
        .when(!compact, |el| el.flex_col())
        .when(compact, |el| el.items_center())
        .w_full()
        .border_1()
        .border_color(border)
        .rounded(px(12.))
        .bg(card_bg)
        .px(px(20.))
        .py(px(if compact { 16. } else { 20. }))
        .gap(px(16.))
        .overflow_hidden()
        .debug_selector(move || format!("home-proposal-card-{pid_str}"))
        .child(body)
        .child(footer)
}
