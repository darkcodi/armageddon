use armageddon_proto::local_api::agents::transcript::{
    Diff, DiffSource, Entry, EntryWhat, OutcomeStatus, ResumedWhy, ToolGlyph,
};
use gpui::{AnyElement, App, IntoElement, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::words::{self, visible};
use crate::{
    inbox::{
        look,
        markdown::{Block, Look, Piece},
    },
    theme::States,
    ui::{self, StyledExt as _, text},
};

/// Only paired backticks change the face. There is no Markdown parser in this path.
pub(super) fn paragraphs(s: &str) -> Vec<Block> {
    visible(s)
        .split("\n\n")
        .map(|mut s| {
            let mut pieces = Vec::new();
            while let Some((plain, rest)) = s.split_once('`')
                && let Some((code, tail)) = rest.split_once('`')
            {
                pieces.push(Piece {
                    text: plain.into(),
                    look: Look::default(),
                });
                pieces.push(Piece {
                    text: code.into(),
                    look: Look {
                        code: true,
                        ..Default::default()
                    },
                });
                s = tail;
            }
            pieces.push(Piece {
                text: s.into(),
                look: Look::default(),
            });
            Block::Text(pieces)
        })
        .collect()
}

fn diff(d: &Diff, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let source = match &d.source {
        DiffSource::Change { label } => visible(label),
        DiffSource::Worktree => "not committed".into(),
    };
    let head = h_flex()
        .gap(px(8.))
        .w_full()
        .child(
            text(12., 400, muted, visible(&d.path))
                .mono()
                .flex_1()
                .min_w_0(),
        )
        .child(text(12., 400, muted, source).mono().min_w_0());
    let mut body = v_flex()
        .py(px(8.))
        .w_full()
        .bg(states.code_background.0)
        .rounded(px(8.))
        .overflow_hidden();
    for (i, hunk) in d.hunks.iter().enumerate() {
        if i > 0 {
            body = body.child(text(12., 400, muted, "…").pl(px(16.)));
        }
        for line in &hunk.lines {
            let (sign, fg, bg) = match (line.old, line.new) {
                (Some(_), None) => (
                    "−",
                    states.diff_del_foreground.0,
                    states.diff_del_background.0,
                ),
                (None, Some(_)) => (
                    "+",
                    states.diff_add_foreground.0,
                    states.diff_add_background.0,
                ),
                _ => ("", muted, states.code_background.0),
            };
            let number = line
                .new
                .or(line.old)
                .map_or_else(String::new, |n| n.to_string());
            body = body.child(
                h_flex()
                    .items_start()
                    .w_full()
                    .bg(bg)
                    .child(
                        text(12., 400, states.foreground_subtle.0, number)
                            .mono()
                            .line_height(px(20.))
                            .w(px(48.))
                            .pr(px(16.))
                            .text_right()
                            .flex_none(),
                    )
                    .child(
                        text(12., 400, fg, sign)
                            .mono()
                            .line_height(px(20.))
                            .w(px(16.))
                            .flex_none(),
                    )
                    .child(
                        text(12., 400, theme.foreground, visible(&line.text))
                            .line_height(px(20.))
                            .mono()
                            .min_h(px(20.))
                            .min_w_0()
                            .flex_1(),
                    ),
            );
        }
    }
    v_flex()
        .w_full()
        .gap(px(8.))
        .child(head)
        .child(body)
        .when(d.cut, |v| {
            v.child(text(12., 400, muted, "Part of this diff was left out"))
        })
        .into_any_element()
}

pub fn entry(
    entry: &Entry,
    prev: Option<&Entry>,
    finding: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let subtle = States::current(cx).foreground_subtle.0;
    let tool = matches!(entry.what, EntryWhat::Tool { .. });
    let previous_tool = prev.is_some_and(|p| matches!(p.what, EntryWhat::Tool { .. }));
    let gap: f32 = match (tool, previous_tool) {
        (true, true) => 0.,
        (true, false) if entry.n == 1 => -4.,
        (_, _) if entry.n == 1 => 0.,
        (true, false) | (false, true) => 12.,
        _ => 16.,
    };
    // A virtualized row clips its contents. Reserve room for the link's
    // outline even between consecutive tool calls with no transcript gap.
    let linked = finding.is_some();
    let body = match &entry.what {
        EntryWhat::Words { text: s } => look::rich(&paragraphs(s), 13., theme.foreground, cx),
        EntryWhat::You { text: s } => v_flex()
            .w_full()
            .gap(px(4.))
            .child(text(12., 500, muted, "You"))
            .child(text(13., 400, theme.foreground, visible(s)))
            .into_any_element(),
        EntryWhat::Diff(d) => diff(d, cx),
        EntryWhat::Ask { ask } => text(12., 400, muted, words::history(ask)).into_any_element(),
        EntryWhat::Resumed { why } => text(
            12.,
            400,
            muted,
            match why {
                ResumedWhy::Retry => "Resumed after retry",
                ResumedWhy::Restart => "Resumed after restart",
            },
        )
        .into_any_element(),
        EntryWhat::EventBatch { events } => text(
            12.,
            400,
            muted,
            format!("{} event(s) batched", events.len()),
        )
        .into_any_element(),
        EntryWhat::Compacted { summary } => text(
            12.,
            400,
            muted,
            summary
                .as_deref()
                .map_or_else(|| "Conversation compacted".into(), visible),
        )
        .into_any_element(),
        EntryWhat::ProposalCreated { .. } => {
            text(12., 400, muted, "Created a proposal").into_any_element()
        }
        EntryWhat::SubagentSpawned { label, .. } => text(
            12.,
            400,
            muted,
            format!("Spawned subagent: {}", visible(label)),
        )
        .into_any_element(),
        EntryWhat::Tool {
            call,
            outcome,
            took_ms,
        } => {
            let icon = match call.glyph() {
                ToolGlyph::Read => "file-text",
                ToolGlyph::Run => "terminal",
                ToolGlyph::Compare => "git-compare",
                ToolGlyph::Search => "search",
                ToolGlyph::Edit => "file-text",
                ToolGlyph::Other => "square-terminal",
            };
            let (verb, code) = words::tool(call, outcome.is_some());
            let result = outcome.as_ref().and_then(|o| words::outcome(call, o));
            let failed = outcome
                .as_ref()
                .is_some_and(|o| o.status != OutcomeStatus::Ok);
            h_flex()
                .w_full()
                .gap(px(10.))
                .min_h(px(28.))
                .child(ui::icon(icon, 14, subtle).flex_none())
                .child(
                    h_flex()
                        .gap(px(4.))
                        .flex_1()
                        .min_w_0()
                        .child(text(13., 400, muted, verb).flex_none())
                        .when_some(finding, |h, link| {
                            h.child(text(13., 400, muted, "·")).child(link)
                        })
                        .when_some(code, |h, c| h.child(look::cut(12., 400, muted, c).mono()))
                        .when_some(result, |h, r| {
                            h.child(text(13., 400, muted, "·")).child(
                                text(
                                    13.,
                                    400,
                                    if failed {
                                        States::current(cx).failed.foreground.0
                                    } else {
                                        muted
                                    },
                                    r,
                                )
                                .flex_none(),
                            )
                        }),
                )
                .when_some(*took_ms, |h, t| {
                    let s = if t % 1000 == 0 {
                        format!("{} s", t / 1000)
                    } else {
                        format!("{:.1} s", t as f64 / 1000.)
                    };
                    h.child(text(12., 400, subtle, s).flex_none())
                })
                .into_any_element()
        }
    };
    let n = entry.n;
    div()
        .debug_selector(move || format!("entry-{n}"))
        .w_full()
        .pt(px(if linked {
            gap.max(ui::RING_OUTSET)
        } else {
            gap
        }))
        .when(linked, |row| row.pb(px(ui::RING_OUTSET)))
        .child(body)
        .into_any_element()
}
