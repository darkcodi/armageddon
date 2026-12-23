//! What the window shows until its workspace is open.
use super::*;
use crate::backend::start::{Phase, Start};

pub(super) enum Choice {
    Retry,
    Quit,
}

pub fn show(ui: &mut Ui, start: &mut Start) {
    // Only the workspace knows the chosen appearance.
    let dark = ui.ctx().system_theme() == Some(eframe::egui::Theme::Dark);
    match page(ui, start.phase(), dark) {
        Some(Choice::Retry) => start.again(),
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
    let waiting = *phase == Phase::Opening;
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
    logo(ui.ctx(), p, pos2(mid, y), 44.);
    y += 50.;
    let height = text.size().y;
    p.galley(pos2(mid, y), text, t.text);
    y += height + 30.;
    if waiting {
        return None;
    }
    let (first, second) = (measure(p, "Try again", 14., "M") + 36., 76.);
    let left = mid - (first + 12. + second) / 2.;
    let retry = t.button(
        ui,
        rect(left, y, first, BTN_MD),
        "Try again",
        None,
        ButtonStyle::Primary,
    );
    let quit = t.button(
        ui,
        rect(left + first + 12., y, second, BTN_MD),
        "Quit",
        None,
        ButtonStyle::Secondary,
    );
    if retry {
        Some(Choice::Retry)
    } else {
        quit.then_some(Choice::Quit)
    }
}
