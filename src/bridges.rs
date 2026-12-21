//! Local examples of v1 hello declarations and scan reports. No bridge is started.
use super::*;
mod coverage;
mod permissions;
mod samples;
mod watch;
use coverage::coverage;
use std::collections::HashMap;
use watch::{Source, Watch};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Coverage,
    Settings,
    Actions,
    Requests,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Never,
    Ask,
    Countdown(u32),
    Always,
}

pub struct Capability {
    kind: &'static str,
    label: &'static str,
    pub level: Level,
    sensitive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Complete,
    Partial,
    Failed,
    Gap,
}

// Half-hour windows, oldest first, in the sample session's last 24 hours.
struct History {
    events: usize,
    history: [Report; 48],
}

impl Default for History {
    fn default() -> Self {
        Self {
            events: 0,
            history: [Report::Gap; 48],
        }
    }
}

impl History {
    fn new(events: usize, exceptions: &[(usize, Report)]) -> Self {
        let mut history = [Report::Complete; 48];
        for &(index, report) in exceptions {
            history[index] = report;
        }
        Self { events, history }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub name: String,
    pub config: String,
    interval: String,
    source: Source,
    watches: Vec<Watch>,
    mentions: bool,
    dms: bool,
}

pub struct Bridge {
    pub settings: Settings,
    pub enabled: bool,
    account: Option<&'static str>,
    reports: HashMap<Watch, History>,
    pub actions: Vec<Capability>,
    pub requests: Vec<Capability>,
    scanned_at: Option<f64>,
}

impl Bridge {
    pub fn custom(name: String, config: String) -> Self {
        Self {
            settings: Settings {
                name,
                config,
                ..Default::default()
            },
            enabled: true,
            account: None,
            reports: HashMap::new(),
            actions: vec![],
            requests: vec![],
            scanned_at: None,
        }
    }

    pub fn status(&self, t: &Theme) -> (&'static str, Color32) {
        if !self.enabled {
            ("Paused", t.subtle)
        } else if self.account.is_none() {
            ("Preview only", t.subtle)
        } else {
            ("Connected", t.green)
        }
    }

    pub fn icon(&self) -> &str {
        if self.account.is_some() {
            &self.settings.name
        } else {
            "terminal"
        }
    }
}

#[derive(Default)]
pub struct BridgePage {
    pub tab: Tab,
    draft: Settings,
    edit: Option<Edit>,
}

enum Edit {
    Confirm(usize),
    Countdown(usize, String),
}

impl BridgePage {
    pub fn open(bridge: &Bridge) -> Self {
        Self {
            draft: bridge.settings.clone(),
            ..Default::default()
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        b: &mut Bridge,
        x: f32,
        mut y: f32,
        w: f32,
    ) -> f32 {
        let p = ui.painter();
        let end = x + w;
        icon(p, b.icon(), pos2(x + 21., y + 26.), 40., t.text);
        fit(
            p,
            x + 59.,
            y + 11.,
            &b.settings.name,
            w - 220.,
            24.,
            "B",
            t.text,
        );
        let (status, ink) = b.status(t);
        p.circle_filled(pos2(x + 64., y + 43.), 4., ink);
        let left = x + 76. + label(p, x + 76., y + 42., status, 14., "M", ink);
        let mut detail = format!("  ·  {}", b.settings.config);
        if let Some(account) = b.account {
            detail.push_str(&format!("  ·  {account}"));
        }
        fit(
            p,
            left,
            y + 42.,
            &detail,
            end - left - 165.,
            14.,
            "R",
            t.muted,
        );
        if t.button(
            ui,
            rect(end - 137., y + 8., 137., 37.),
            if b.enabled {
                "Pause bridge"
            } else {
                "Resume bridge"
            },
            "",
            "outline",
        ) {
            b.enabled = !b.enabled;
        }
        y += 76.;
        let divider = y + 42.;
        t.rule(p, x, divider, w);
        let mut left = x;
        for (tab, name) in [
            (Tab::Coverage, "Coverage"),
            (Tab::Settings, "Settings"),
            (Tab::Actions, "Actions"),
            (Tab::Requests, "Requests"),
        ] {
            let width = measure(p, name, 15., "M");
            if t.hit(ui, rect(left - 9., y, width + 18., 38.), name) && self.tab != tab {
                self.tab = tab;
                self.edit = None;
            }
            let active = self.tab == tab;
            label(
                p,
                left,
                y + 19.,
                name,
                15.,
                "M",
                if active { t.text } else { t.muted },
            );
            if active {
                p.rect_filled(rect(left, y + 41., width, 3.), 2, t.orange);
            }
            left += width + 34.;
        }
        match self.tab {
            Tab::Coverage => coverage(ui, t, b, x, divider + 26., w),
            Tab::Settings => self.settings(ui, t, b, x, divider + 26., w),
            Tab::Actions | Tab::Requests => self.permissions(ui, t, b, x, divider, w),
        }
    }

    fn settings(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        b: &mut Bridge,
        x: f32,
        mut y: f32,
        w: f32,
    ) -> f32 {
        let p = &ui.painter().clone();
        let draft = &mut self.draft;
        let custom = draft.source == Source::Custom;
        if custom {
            label(p, x, y + 10., "Name", 15., "M", t.text);
            t.input(
                ui,
                rect(x, y + 32., w, 46.),
                "custom-name",
                &mut draft.name,
                "Bridge name",
                false,
            );
            y += 100.;
        }
        label(
            p,
            x,
            y + 10.,
            if custom {
                "Local executable"
            } else {
                "Workspace address"
            },
            15.,
            "M",
            t.text,
        );
        t.input(
            ui,
            rect(x, y + 32., w, 46.),
            "address",
            &mut draft.config,
            "",
            false,
        );
        y += 103.;
        let mut valid = !draft.name.trim().is_empty() && !draft.config.trim().is_empty();
        if custom {
            y = para(
                p,
                x,
                y,
                w,
                "Preview only. No executable will run.",
                15.,
                t.muted,
            ) + 25.;
        } else {
            label(p, x, y + 22., "Scan every", 15., "M", t.text);
            t.input(
                ui,
                rect(x + 105., y, 78., 45.),
                "interval",
                &mut draft.interval,
                "",
                false,
            );
            let interval_ok = number(&draft.interval, 60).is_some();
            valid &= interval_ok;
            label(
                p,
                x + 196.,
                y + 22.,
                if interval_ok {
                    "minutes"
                } else {
                    "Enter 1 to 60 minutes"
                },
                15.,
                "R",
                if interval_ok { t.muted } else { t.orange },
            );
            let (bottom, watches_valid) = draft.watch_editor(ui, t, x, y + 67., w);
            y = bottom;
            valid &= watches_valid;
        }
        t.rule(p, x, y, w);
        y += 21.;
        let changed = *draft != b.settings;
        if t.button(
            ui,
            rect(x + w - 140., y, 140., 38.),
            "Save changes",
            "",
            if valid && changed { "main" } else { "off" },
        ) {
            draft.name = draft.name.trim().into();
            draft.config = draft.config.trim().into();
            draft.interval = draft.interval.trim_start_matches('0').into();
            for item in &mut draft.watches {
                item.normalize(draft.source);
            }
            draft.watches.retain(|item| !item.empty());
            if draft.config != b.settings.config {
                b.reports.clear();
            }
            b.settings = draft.clone();
            b.scanned_at = None;
            self.tab = Tab::Coverage;
        }
        if changed && t.button(ui, rect(x, y, 100., 38.), "Discard", "", "outline") {
            *draft = b.settings.clone();
        }
        y + 48.
    }
}

fn number(text: &str, max: u32) -> Option<u32> {
    if !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| (1..=max).contains(n))
}
