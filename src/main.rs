#![allow(clippy::too_many_arguments)]
mod art;
mod backend;
mod domain;
mod live;
mod providers;
mod runtime;
mod scans;
mod schedule;
mod splunk;
mod ui;

use domain::{Command, State};
use eframe::egui::{Ui, ViewportBuilder};
use std::{collections::VecDeque, sync::Arc, time::Duration};

enum Session {
    Live {
        backend: backend::Backend,
        state: Arc<State>,
    },
    Demo(backend::demo::Demo),
}

impl Session {
    fn poll(&mut self, ctx: &eframe::egui::Context) -> &State {
        match self {
            Self::Live { backend, state } => {
                if let Some(next) = backend.poll() {
                    *state = next;
                }
                state
            }
            Self::Demo(demo) => {
                ctx.request_repaint_after(Duration::from_secs(1));
                demo.tick(domain::now());
                demo.state()
            }
        }
    }

    fn submit(&mut self, cmd: Command, ctx: &eframe::egui::Context) -> Result<(), Box<Command>> {
        match self {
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
        let state = self.session.poll(ui.ctx());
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|a| a == "--previews") {
        return live::render::generate();
    }
    let demo = std::env::args().any(|a| a == "--demo");
    eframe::run_native(
        if demo {
            "Armageddon · Offline demo"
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
            ui::setup(&cc.egui_ctx);
            let session = if demo {
                Session::Demo(backend::demo::Demo::new()?)
            } else {
                let (backend, state) =
                    backend::Backend::start(cc.egui_ctx.clone()).map_err(std::io::Error::other)?;
                Session::Live { backend, state }
            };
            Ok(Box::new(DesktopApp {
                session,
                live: live::Live::new(&cc.egui_ctx),
                pending: Default::default(),
            }))
        }),
    )?;
    Ok(())
}
