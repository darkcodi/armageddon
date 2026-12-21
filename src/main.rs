#![allow(clippy::too_many_arguments)]
mod art;
mod backend;
mod bridges;
mod domain;
mod events;
mod live;
mod model;
mod pages;
mod providers;
mod render;
mod runtime;
mod scans;
mod sdk;
mod sorting;
mod splunk;
mod thread;
mod tools;
mod ui;
use art::*;
use eframe::egui::*;
use model::{Decision, Model, ProposalKind, Screen};
use ui::Theme;
use ui::*;

const SETTINGS: [(Screen, &str, &str); 3] = [
    (Screen::Bridges, "Bridges", "plug"),
    (Screen::Tools, "MCP & Tools", "code"),
    (Screen::Rules, "Guidelines", "Guideline"),
];

struct Concept {
    m: Model,
    dark: bool,
    small: bool,
    view: [TextureHandle; 2],
}
impl Concept {
    fn new(ctx: &Context) -> Self {
        setup(ctx);
        Self {
            m: Model::default(),
            dark: false,
            small: false,
            view: [false, true]
                .map(|dark| ctx.load_texture("Dusk", landscape(dark), TextureOptions::NEAREST)),
        }
    }
    fn show(&mut self, ui: &mut Ui) {
        let t = Theme::new(self.dark);
        *ui.visuals_mut() = if t.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        ui.visuals_mut().override_text_color = Some(t.text);
        ui.visuals_mut().selection.bg_fill = t.warm;
        let area = ui.max_rect();
        let w = area.width();
        let h = area.height();
        let side = if self.small { 68. } else { 264. };
        let p = &ui.painter().clone();
        p.rect_filled(area, 0, t.bg);
        self.sidebar(ui, &t, side, h);
        let m = &mut self.m;
        m.tick_sorting(ui);
        let screen = m.screen;
        let in_stream = matches!(
            screen,
            Screen::Thread | Screen::Events | Screen::Wake(_) | Screen::Agents | Screen::Attach
        );
        let chat = matches!(screen, Screen::Thread | Screen::SortingHat);
        let hat = matches!(screen, Screen::SortingHat | Screen::HatAttach);
        let title = match screen {
            Screen::SortingHat | Screen::HatAttach => "The Sorting Hat",
            Screen::Queue | Screen::Review(_) => "Proposals",
            Screen::AllEvents => "Events",
            s if s.settings_section().is_some() => "Settings",
            Screen::New => "New workstream",
            _ => &m.streams[m.active].name,
        };
        let show_back = matches!(screen, Screen::Events | Screen::Wake(_));
        let title_x = if show_back { side + 59. } else { side + 30. };
        fit(p, title_x, 34., title, w - title_x - 290., 19., "B", t.text);
        if show_back && t.button(ui, rect(side + 15., 17., 34., 34.), "", "back", "") {
            m.go(Screen::Thread);
            // Back returns to the wake you opened, even far up the thread.
            m.jumped = false;
        }
        if hat {
            m.sorting_status(p, &t, w);
        } else if in_stream {
            for (i, (s, k, name)) in [
                (Screen::Events, "events", "Events"),
                (Screen::Agents, "agents", "Agents"),
            ]
            .into_iter()
            .enumerate()
            {
                let x = w - 243. + i as f32 * 111.;
                let n = if i == 0 {
                    m.linked_events(m.active).len()
                } else {
                    m.streams[m.active].tasks.len()
                };
                if t.hit(ui, rect(x, 16., 108., 36.), k) {
                    m.go(if screen == s { Screen::Thread } else { s });
                }
                if screen == s {
                    p.rect_filled(rect(x, 16., 108., 36.), 8, t.side);
                }
                icon(p, k, pos2(x + 17., 34.), 17., t.muted);
                label(p, x + 32., 34., name, 14., "M", t.ink);
                p.rect_filled(rect(x + 81., 24., 20., 20.), 6, t.hover);
                p.text(
                    pos2(x + 91., 34.),
                    Align2::CENTER_CENTER,
                    n.to_string(),
                    font(12., "M"),
                    t.muted,
                );
            }
        } else if screen == Screen::Tools {
            m.tools.actions(ui, &t, w - 28.);
        }
        t.rule(p, side, 68., w - side);
        let width = if matches!(screen, Screen::AllEvents | Screen::Events | Screen::Wake(_)) {
            (w - side - 60.).min(1140.)
        } else {
            (w - side - 80.).min(756.)
        };
        let x = (w + side - width) / 2.;
        let end = if chat { h - 140. } else { h };
        let viewport = rect(side + 1., 69., w - side - 1., end - 69.);
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(viewport)
                .id_salt((screen, if hat { None } else { Some(m.active) })),
        );
        child.set_clip_rect(viewport);
        let jump = std::mem::take(&mut m.jumped);
        let scroll = ScrollArea::vertical().auto_shrink([false, false]);
        let scroll = if jump && !chat {
            scroll.vertical_scroll_offset(0.)
        } else {
            scroll
        };
        scroll.animated(!jump).show(&mut child, |ui| {
            let y = ui.max_rect().top();
            let bottom = match screen {
                Screen::Thread => m.thread(ui, &t, x, y, width),
                Screen::SortingHat => m.sorting_thread(ui, &t, x, y, width),
                _ => m.page(ui, &t, x, y, width, screen),
            };
            ui.set_min_height((bottom - y + 25.).max(1.));
            if jump && chat {
                ui.scroll_to_rect(ui.min_rect(), Some(Align::BOTTOM));
            }
        });
        if chat && m.screen == screen {
            m.composer(ui, &t, x, end + 12., width);
        }
    }
    fn sidebar(&mut self, ui: &mut Ui, t: &Theme, w: f32, h: f32) {
        let p = &ui.painter().clone();
        let full = w > 100.;
        let m = &mut self.m;
        p.rect_filled(rect(0., 0., w, h), 0, t.side);
        if full {
            icon(p, "logo", pos2(34., 34.), 29., t.orange);
            label(p, 56., 34., "Armageddon", 18., "B", t.text);
        }
        if t.button(ui, rect(w - 51., 17., 34., 34.), "", "sidebar", "") {
            self.small = !self.small;
        }
        let pending = m
            .proposals
            .iter()
            .filter(|p| p.decision == Decision::Pending)
            .count();
        for (i, (s, name, k)) in [
            (Screen::Queue, "Proposals", "queue"),
            (Screen::AllEvents, "Events", "events"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 92. + i as f32 * 41.;
            let r = rect(13., y - 19., w - 26., 38.);
            if t.hit(ui, r, name) {
                m.go(s);
            }
            if m.screen == s || s == Screen::Queue && matches!(m.screen, Screen::Review(_)) {
                t.box_at(p, r, 9);
            }
            icon(p, k, pos2(34., y), 19., t.ink);
            if full {
                label(p, 56., y, name, 15., "M", t.ink);
                if i == 0 && pending > 0 {
                    p.rect_filled(rect(w - 46., y - 11., 23., 22.), 7, t.warm);
                    p.text(
                        pos2(w - 34.5, y),
                        Align2::CENTER_CENTER,
                        pending.to_string(),
                        font(13., "B"),
                        t.orange,
                    );
                }
            }
        }
        let pinned = rect(13., 155., w - 26., 38.);
        let hat = ui
            .interact(pinned, ui.scope_id().with("hat"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("The Sorting Hat · Pinned");
        if hat.clicked() {
            m.go(Screen::SortingHat);
        }
        if matches!(m.screen, Screen::SortingHat | Screen::HatAttach) {
            t.box_at(p, pinned, 9);
        } else if hat.hovered() || hat.has_focus() {
            p.rect_filled(pinned, 9, t.hover);
        }
        let y = pinned.center().y;
        sorting_hat(p, pos2(34., y), 1.6, t.dark);
        if full {
            label(p, 56., y, "The Sorting Hat", 15., "M", t.ink);
        }
        let floor = h - 64.;
        let section = m.screen.settings_section();
        let heading = if section.is_some() {
            "Settings"
        } else {
            "Workstreams"
        };
        if full {
            label(p, 24., 231., heading, 13., "M", t.subtle);
        }
        if section.is_none() && t.button(ui, rect(w - 50., 215., 32., 32.), "", "plus", "") {
            m.go(Screen::New);
        }
        let count = if section.is_some() {
            SETTINGS.len()
        } else {
            m.streams.iter().filter(|s| !s.archived).count()
        };
        let list_height = count as f32 * 42.;
        let limit = (252. + list_height).min(floor);
        let area = rect(0., 252., w, limit - 252.);
        let mut list = ui.new_child(UiBuilder::new().max_rect(area).id_salt(heading));
        list.set_clip_rect(area);
        ScrollArea::vertical().show(&mut list, |ui| {
            let mut cy = ui.max_rect().top() + 21.;
            ui.set_min_height(list_height);
            if let Some(active) = section {
                m.settings_rows(ui, t, active, w, cy);
                return;
            }
            let p = ui.painter();
            for i in 0..m.streams.len() {
                if m.streams[i].archived {
                    continue;
                }
                let r = rect(13., cy - 19., w - 26., 38.);
                if t.hit(ui, r, &format!("stream{i}")) {
                    m.open(i);
                }
                let active = m.active == i
                    && matches!(
                        m.screen,
                        Screen::Thread
                            | Screen::Events
                            | Screen::Wake(_)
                            | Screen::Agents
                            | Screen::Attach
                    );
                if active {
                    t.box_at(p, r, 9);
                }
                sprite(p, i, pos2(34., cy), 1.7, t.dark);
                if full {
                    fit(
                        p,
                        55.,
                        cy,
                        &m.streams[i].name,
                        w - 102.,
                        15.,
                        if active { "M" } else { "R" },
                        if active { t.text } else { t.ink },
                    );
                    if m.pending(i) {
                        p.circle_filled(pos2(w - 33., cy), 3.5, t.orange);
                    }
                }
                cy += 42.;
            }
        });
        if full && floor - limit > 90. {
            let height = (floor - limit - 6.).min(176.);
            p.image(
                self.view[self.dark as usize].id(),
                rect(0., floor - height, w, height),
                rect(0., 0., 1., 1.),
                Color32::WHITE,
            );
        }
        let (glyph, name) = if section.is_some() {
            ("back", "Back to workspace")
        } else {
            ("settings", "Settings")
        };
        let button = ui
            .interact(
                rect(13., h - 50., if full { w - 72. } else { 42. }, 38.),
                ui.scope_id().with(name),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        if button.clicked() {
            if section.is_some() {
                m.back_to_workspace();
            } else {
                m.go(Screen::Bridges);
            }
        }
        if button.hovered() || button.has_focus() {
            p.rect_filled(button.rect, 8, t.hover);
        }
        icon(p, glyph, pos2(34., h - 31.), 19., t.ink);
        if !full {
            button.on_hover_text(name);
        } else {
            label(p, 56., h - 31., name, 15., "M", t.ink);
            if t.button(
                ui,
                rect(w - 51., h - 48., 34., 34.),
                "",
                if t.dark { "sun" } else { "moon" },
                "",
            ) {
                self.dark = !self.dark;
            }
        }
        p.vline(w, 0.0..=h, (1., t.line));
    }
}

impl Model {
    fn settings_rows(&mut self, ui: &Ui, t: &Theme, active: Screen, w: f32, mut cy: f32) {
        let p = ui.painter();
        let full = w > 100.;
        for (screen, name, glyph) in SETTINGS {
            let r = rect(13., cy - 19., w - 26., 38.);
            let row = ui
                .interact(r, ui.scope_id().with(screen), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            if row.clicked() && self.screen != screen {
                self.go(screen);
            }
            let selected = active == screen;
            if selected {
                t.box_at(p, r, 9);
            } else if row.hovered() || row.has_focus() {
                p.rect_filled(r, 9, t.hover);
            }
            icon(
                p,
                glyph,
                pos2(34., cy),
                19.,
                if selected { t.orange } else { t.ink },
            );
            if full {
                label(
                    p,
                    56.,
                    cy,
                    name,
                    15.,
                    "M",
                    if selected { t.text } else { t.ink },
                );
                if screen == Screen::Tools && self.tools.dirty() {
                    p.circle_filled(pos2(w - 33., cy), 3.5, t.orange);
                }
            } else {
                row.on_hover_text(name);
            }
            cy += 42.;
        }
    }
}

impl eframe::App for Concept {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}
struct DesktopApp {
    backend: backend::Backend,
    state: std::sync::Arc<domain::State>,
    live: live::Live,
    pending: std::collections::VecDeque<domain::Command>,
}
impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        if let Some(next) = self.backend.poll() {
            self.state = next;
        }
        self.live
            .show(ui, &self.state, &mut |cmd| self.pending.push_back(cmd));
        while let Some(cmd) = self.pending.pop_front() {
            if let Err(cmd) = self.backend.submit(cmd) {
                self.pending.push_front(*cmd);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(50));
                break;
            }
        }
    }
}
fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--previews") {
        render::generate();
        return Ok(());
    }
    let demo = std::env::args().any(|a| a == "--demo");
    eframe::run_native(
        if demo {
            "Armageddon · Design preview"
        } else {
            "Armageddon"
        },
        eframe::NativeOptions {
            viewport: ViewportBuilder::default()
                .with_inner_size([1220., 850.])
                .with_min_inner_size([960., 650.]),
            ..Default::default()
        },
        Box::new(move |cc| {
            if demo {
                return Ok(Box::new(Concept::new(&cc.egui_ctx)));
            }
            setup(&cc.egui_ctx);
            let (backend, state) =
                backend::Backend::start(cc.egui_ctx.clone()).map_err(std::io::Error::other)?;
            Ok(Box::new(DesktopApp {
                backend,
                state,
                live: live::Live::new(&cc.egui_ctx),
                pending: Default::default(),
            }))
        }),
    )
}

#[cfg(test)]
mod tests;
