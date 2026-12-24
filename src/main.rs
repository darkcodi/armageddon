#![allow(clippy::too_many_arguments)]
mod art;
mod backend;
mod discovery;
mod domain;
mod event;
mod history;
mod live;
mod providers;
mod related;
mod runtime;
mod scans;
mod schedule;
mod setup;
mod splunk;
mod ui;

use domain::{Command, State};
use eframe::egui::{Ui, ViewportBuilder};
use std::{collections::VecDeque, sync::Arc, time::Duration};

const APP_ID: &str = include_str!("../assets/app-id").trim_ascii();

fn viewport() -> Result<ViewportBuilder, Box<dyn std::error::Error>> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/256.png"))?;
    Ok(ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(icon)
        .with_inner_size([1220., 850.])
        .with_min_inner_size([960., 650.]))
}

enum Session {
    Opening(backend::start::Start),
    Live {
        backend: backend::Backend,
        state: Arc<State>,
    },
    Demo(backend::demo::Demo),
}

impl Session {
    fn poll(&mut self, ui: &mut Ui) -> Option<&State> {
        if let Self::Opening(start) = self {
            if let Some((backend, state)) = start.poll() {
                *self = Self::Live { backend, state };
            } else {
                live::start::show(ui, start);
            }
        }
        match self {
            Self::Opening(_) => None,
            Self::Live { backend, state } => {
                if let Some(next) = backend.poll() {
                    *state = next;
                }
                Some(state)
            }
            Self::Demo(demo) => {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                demo.tick(domain::now());
                Some(demo.state())
            }
        }
    }

    fn submit(&mut self, cmd: Command, ctx: &eframe::egui::Context) -> Result<(), Box<Command>> {
        match self {
            Self::Opening(_) => Err(Box::new(cmd)),
            Self::Live { backend, .. } => backend.submit(cmd),
            Self::Demo(demo) => {
                demo.submit(cmd);
                ctx.request_repaint();
                Ok(())
            }
        }
    }
}

struct DesktopApp {
    session: Session,
    live: live::Live,
    pending: VecDeque<Command>,
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let Some(state) = self.session.poll(ui) else {
            return;
        };
        self.live
            .show(ui, state, &mut |cmd| self.pending.push_back(cmd));
        while let Some(cmd) = self.pending.pop_front() {
            if let Err(cmd) = self.session.submit(cmd, ui.ctx()) {
                self.pending.push_front(*cmd);
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                break;
            }
        }
    }
}

fn main() -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("bridge") {
        return Ok(backend::protocol::run_builtin()?);
    }
    if matches!(
        std::env::args_os()
            .nth(1)
            .as_deref()
            .and_then(std::ffi::OsStr::to_str),
        Some("mcp" | "hook" | "doctor")
    ) {
        return backend::claude::helper();
    }
    let mut previews = std::env::args().skip_while(|a| a != "--previews");
    if previews.next().is_some() {
        let only = previews.next().unwrap_or_default();
        return live::render::generate(&only).map(|()| std::process::ExitCode::SUCCESS);
    }
    let demo = std::env::args().any(|a| a == "--demo");
    eframe::run_native(
        if demo {
            "Armageddon · Offline demo"
        } else {
            "Armageddon"
        },
        eframe::NativeOptions {
            viewport: viewport()?,
            // The app adds its own.
            system_font_fallback: false,
            ..Default::default()
        },
        Box::new(move |cc| {
            ui::setup(&cc.egui_ctx);
            ui::system_fonts(&cc.egui_ctx);
            let session = if demo {
                Session::Demo(backend::demo::Demo::new()?)
            } else {
                Session::Opening(backend::start::Start::new(cc.egui_ctx.clone()))
            };
            Ok(Box::new(DesktopApp {
                session,
                live: live::Live::new(&cc.egui_ctx),
                pending: Default::default(),
            }))
        }),
    )?;
    Ok(std::process::ExitCode::SUCCESS)
}

#[test]
fn desktop_entry_matches_the_native_window() {
    let viewport = viewport().unwrap();
    let id = viewport.app_id.unwrap();
    let entry = include_str!("../assets/dev.armageddon.Armageddon.desktop");
    for key in ["Icon", "StartupWMClass"] {
        assert!(entry.lines().any(|line| line == format!("{key}={id}")));
    }
    let icon = viewport.icon.unwrap();
    assert_eq!((icon.width, icon.height), (256, 256));
    assert_eq!(icon.rgba.len(), 256 * 256 * 4);
}
