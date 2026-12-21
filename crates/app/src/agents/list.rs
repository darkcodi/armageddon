//! Shared agent row helpers (`color`, `glyph`, `elapsed`, `cost`, `heading`) retained for
//! Wave 3 Part 2's Workstream Split View.

use armageddon_proto::local_api::agents::SessionBrief;
use gpui::{AnyElement, App, Hsla, div, prelude::*, px};
use gpui_component::ActiveTheme as _;

use super::words::{Glyph, Tone};
use crate::{theme::States, ui};

pub fn color(t: Tone, cx: &App) -> Hsla {
    let states = States::current(cx);
    match t {
        Tone::Needs => states.needs_you.foreground.0,
        Tone::Accent => states.working.foreground.0,
        Tone::Failed => states.failed.foreground.0,
        Tone::Muted => cx.theme().muted_foreground,
    }
}

pub fn glyph(g: Glyph, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let muted = states.foreground_subtle.0;
    let image = match g {
        Glyph::Dot => ui::dot(states.needs_you.solid.0).into_any_element(),
        Glyph::Spinner => ui::spinner("working", states.working.solid.0).into_any_element(),
        Glyph::Hollow => div()
            .size(px(8.))
            .rounded_full()
            .border_1()
            .border_color(muted)
            .into_any_element(),
        Glyph::Done => ui::icon("circle-check", 16, states.good.foreground.0).into_any_element(),
        Glyph::Failed => ui::icon("circle-x", 16, states.failed.foreground.0).into_any_element(),
        Glyph::Live => ui::icon("keyboard", 16, muted).into_any_element(),
        Glyph::Paused => ui::icon("circle-pause", 16, muted).into_any_element(),
    };
    ui::glyph_box().child(image).into_any_element()
}

pub fn elapsed(s: &SessionBrief, now: jiff::Timestamp) -> String {
    let extra = s.running_since.as_ref().map_or(0, |t| {
        now.as_millisecond()
            .saturating_sub(t.as_jiff().as_millisecond())
            .max(0) as u64
    });
    let minutes = s.ran_ms.saturating_add(extra) / 60_000;
    if minutes == 0 {
        String::new()
    } else {
        format!("{minutes} min")
    }
}

pub fn cost(s: &SessionBrief) -> String {
    s.cost_micros.map_or_else(String::new, |n| {
        let cents = n.saturating_add(5000) / 10000;
        format!("${}.{:02}", cents / 100, cents % 100)
    })
}
