//! What the window shows until its workspace is open.
use super::*;
use crate::backend::start::{Phase, Start};

pub(super) enum Choice {
    Retry,
    Stop,
    Quit,
}

pub fn show(ui: &mut Ui, start: &mut Start) {
    // Only the workspace knows the chosen appearance.
    let dark = ui.ctx().system_theme() == Some(eframe::egui::Theme::Dark);
    match page(ui, start.phase(), dark) {
        Some(Choice::Retry) => start.again(false),
        Some(Choice::Stop) => start.again(true),
        Some(Choice::Quit) => ui.ctx().send_viewport_cmd(ViewportCommand::Close),
        None => {}
    }
}

pub(super) fn page(ui: &mut Ui, phase: &Phase, dark: bool) -> Option<Choice> {
    let t = Theme::new(dark);
    let area = ui.max_rect();
    let p = &ui.painter().clone();
    p.rect_filled(area, 0, t.bg);
    let mid = area.center().x;
    let waiting = matches!(phase, Phase::Opening | Phase::Stopping);
    let mut text = text::LayoutJob::simple(
        phase.text().into(),
        font(17., "R"),
        if waiting { t.muted } else { t.text },
        520.,
    );
    text.halign = Align::Center;
    text.sections[0].format.line_height = Some(26.);
    let text = p.layout_job(text);
    let mut y = area.top() + area.height() * 0.36;
    icon(p, "logo", pos2(mid, y), 44., t.orange);
    y += 50.;
    let height = text.size().y;
    p.galley(pos2(mid, y), text, t.text);
    y += height + 30.;
    if waiting {
        return None;
    }
    let (name, choice) = if *phase == Phase::Service {
        ("Stop it and continue", Choice::Stop)
    } else {
        ("Try again", Choice::Retry)
    };
    let (first, second) = (measure(p, name, 14., "M") + 36., 76.);
    let left = mid - (first + 12. + second) / 2.;
    let go = t.button(ui, rect(left, y, first, 38.), name, "", "main");
    let quit = t.button(
        ui,
        rect(left + first + 12., y, second, 38.),
        "Quit",
        "",
        "outline",
    );
    if go {
        Some(choice)
    } else {
        quit.then_some(Choice::Quit)
    }
}
