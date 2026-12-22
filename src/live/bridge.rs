use super::*;
use crate::scans::{Health, Window};
use events::source_icon;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Coverage,
    Settings,
    Actions,
    Requests,
}

#[derive(Default)]
pub(super) struct BridgeEdit {
    pub(super) tab: Tab,
    connection: Connection,
    scopes: String,
    interval: String,
    pub secret: Zeroizing<String>,
    permission: Option<(String, Policy)>,
    seconds: String,
    disconnect: bool,
}

impl BridgeEdit {
    pub fn from_connection(c: &Connection) -> Self {
        Self {
            connection: c.clone(),
            scopes: c.scopes.join("\n"),
            interval: c.interval.to_string(),
            ..Self::default()
        }
    }

    pub(super) fn create(source: Source) -> Self {
        let mut edit = Self::from_connection(&Connection {
            source,
            name: if source == Source::Custom {
                String::new()
            } else {
                source.name().to_owned()
            },
            address: match source {
                Source::GitLab => "https://gitlab.com",
                Source::Slack => crate::providers::SLACK_MCP,
                _ => "",
            }
            .into(),
            enabled: source != Source::Custom,
            mentions: source == Source::Slack,
            interval: 5,
            ..Default::default()
        });
        edit.tab = Tab::Settings;
        edit
    }

    fn tabs(&mut self, a: &mut Page) {
        let (p, t) = (a.ui.painter(), a.t);
        let mut left = a.x;
        t.rule(p, left, a.y + 42., a.w);
        for (tab, name) in [
            (Tab::Coverage, "Coverage"),
            (Tab::Settings, "Settings"),
            (Tab::Actions, "Actions"),
            (Tab::Requests, "Requests"),
        ] {
            let width = measure(p, name, 15., "M");
            if t.hit(a.ui, rect(left - 9., a.y, width + 18., 38.), name) && self.tab != tab {
                self.tab = tab;
                self.disconnect = false;
                self.permission = None;
            }
            let selected = self.tab == tab;
            label(
                p,
                left,
                a.y + 19.,
                name,
                15.,
                "M",
                if selected { t.text } else { t.muted },
            );
            if selected {
                p.rect_filled(rect(left, a.y + 41., width, 3.), 2, t.orange);
            }
            left += width + 34.;
        }
        a.y += 68.;
    }

    fn edit(&mut self, a: &mut Page, busy: bool, demo: bool) -> Option<Command> {
        let (t, p) = (a.t, a.ui.painter().clone());
        let c = &mut self.connection;
        let fresh = c.id == 0;
        let (address, credential, watch, hint, help) = match c.source {
            Source::GitLab => (
                "https://gitlab.com",
                "Personal access token",
                "Projects",
                "group/project",
                "Your merge requests and reviews are included across projects.",
            ),
            Source::Slack => (
                "",
                "",
                "Channel IDs",
                "C06NKSERR6V",
                "Find channel IDs in Slack channel details.",
            ),
            Source::Jira => (
                "https://company.atlassian.net",
                "API token",
                "Project keys",
                "PAY",
                "Assigned and watched issues are included.",
            ),
            Source::Sentry => (
                "https://sentry.io/organization-slug",
                "Auth token",
                "Project slugs",
                "payments-api",
                "Include your organization slug in the URL. Assigned issues are included.",
            ),
            Source::Splunk => (
                "https://logs.company.com:8089",
                "Bearer token",
                "Named queries",
                "checkout=index=app service=checkout",
                "Use name=query for each search. Only supported SPL commands can run.",
            ),
            Source::Custom => (
                "/absolute/path/to/bridge",
                "",
                "Scopes",
                "Scope name",
                "A custom executable runs with your full local user permissions. Only enable programs you trust. Adding a bridge leaves it paused.",
            ),
        };
        a.field("Name", &mut c.name, c.source.name(), 46.);
        let custom = c.source == Source::Custom;
        if c.source == Source::Slack {
            if !c.credential.is_empty() {
                a.note(crate::providers::RECONNECT);
                return None;
            }
            a.note(if demo {
                "Demo mode simulates Slack without running Claude Code."
            } else {
                "Sign in to Claude Code and connect Slack in Claude.ai Settings → Connectors."
            });
            a.y += 12.;
        } else if fresh {
            a.field(
                if custom {
                    "Local executable"
                } else {
                    "Workspace address"
                },
                &mut c.address,
                address,
                46.,
            );
            if c.source == Source::Jira {
                a.field("Jira email", &mut c.username, "you@company.com", 46.);
            }
        } else {
            a.note(&format!("{}   {}", c.address, c.username));
            a.y += 20.;
        }
        if c.source.needs_token() {
            label(&p, a.x, a.y + 10., credential, 15., "M", t.text);
            right(
                &p,
                a.end(),
                a.y + 10.,
                if demo {
                    "Offline demo · Token disabled"
                } else {
                    "Stored in your OS credential store"
                },
                13.,
                t.muted,
            );
            let r = rect(a.x, a.y + 31., a.w, 46.);
            p.rect(r, 9, t.bg, (1., t.line), StrokeKind::Inside);
            let mut inner = a.ui.new_child(
                UiBuilder::new()
                    .max_rect(r.shrink(12.))
                    .id_salt("credential"),
            );
            inner.set_clip_rect(a.ui.clip_rect().intersect(r));
            let mut response = TextEdit::singleline(&mut *self.secret)
                .interactive(!demo)
                .password(true)
                .margin(0)
                .frame(Frame::NONE)
                .font(font(16., "R"))
                .text_color(t.text)
                .desired_width(a.w - 24.)
                .hint_text(if demo {
                    "No token needed"
                } else if fresh {
                    "Enter token"
                } else {
                    "Leave blank to keep current token"
                })
                .show(&mut inner);
            response.state.clear_undoer();
            a.y += 99.;
        }
        a.note(if demo && custom {
            "Use any absolute path. Demo mode simulates scans without running the executable."
        } else {
            help
        });
        a.y += 14.;
        if !custom {
            a.field(
                &format!("{watch}  ·  One per line"),
                &mut self.scopes,
                hint,
                96.,
            );
        }
        if c.source == Source::Slack {
            for (name, value) in [
                ("Mentions", &mut c.mentions),
                ("Direct messages", &mut c.dms),
            ] {
                label(&p, a.x, a.y + 19., name, 15., "M", t.text);
                if let Some(on) = t.segments(
                    a.ui,
                    name,
                    a.end(),
                    a.y,
                    *value,
                    [(false, "Off", 62.), (true, "On", 62.)].into_iter(),
                ) {
                    *value = on;
                }
                a.y += 50.;
            }
        }
        label(
            &p,
            a.x,
            a.y + 23.,
            "Scan interval  ·  1 to 60 minutes",
            15.,
            "M",
            t.text,
        );
        t.input(
            a.ui,
            rect(a.end() - 98., a.y, 98., 46.),
            "interval",
            &mut self.interval,
            "5",
            false,
        );
        a.y += 68.;
        let interval = self
            .interval
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=60).contains(n));
        let ready = interval.is_some()
            && !c.address.trim().is_empty()
            && !c.name.trim().is_empty()
            && (demo || !fresh || !c.source.needs_token() || !self.secret.trim().is_empty())
            && (c.source != Source::Jira || !c.username.trim().is_empty());
        if !fresh {
            a.note("Saving these settings invalidates pending approvals for this bridge.");
            a.y += 18.;
        }
        let button = if fresh && custom {
            "Add paused bridge"
        } else if fresh {
            "Connect and scan"
        } else {
            "Save changes"
        };
        let save = a.action(button, "", primary(ready && !busy));
        a.y += 57.;
        if save {
            c.interval = interval?;
            c.name = c.name.trim().to_owned();
            c.address = c.address.trim().to_owned();
            c.username = c.username.trim().to_owned();
            c.scopes = self
                .scopes
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            return Some(Command::Connect {
                connection: Box::new(c.clone()),
                secret: self.secret.trim().into(),
            });
        }
        None
    }
}

impl Desktop<'_> {
    pub(super) fn bridges(&mut self, a: &mut Page) {
        a.ui.ctx().request_repaint_after(Duration::from_secs(1));
        a.heading(
            "Bridges",
            "Manage the sources that supply events and receive approved actions.",
        );
        let t = a.t;
        for c in &self.s.connections {
            let (status, color) = connection_status(c, t);
            if a.row(
                &format!("connection-{}", c.id),
                source_icon(c.source),
                &c.name,
                &c.address,
                status,
                color,
            ) {
                self.v.bridge = BridgeEdit::from_connection(c);
                self.v.go(Bridge(c.id));
            }
        }
        if !self.s.connections.is_empty() {
            a.y += 25.;
            a.subhead("Connect another bridge");
        }
        for source in Source::ALL {
            let help = match source {
                Source::GitLab => "Merge requests, reviews and project activity",
                Source::Slack => "Channels, mentions and DMs via Claude Code",
                Source::Jira => "Assigned and watched issues, projects",
                Source::Sentry => "Assigned issues and project errors",
                Source::Splunk => "Named searches and log records",
                Source::Custom => "Local executable  ·  Starts paused",
            };
            let custom = source == Source::Custom;
            if a.row(
                source.name(),
                source_icon(source),
                if custom {
                    "Custom bridge"
                } else {
                    source.name()
                },
                help,
                if custom { "Add" } else { "Connect" },
                t.muted,
            ) {
                self.v.bridge = BridgeEdit::create(source);
                self.v.go(Bridge(0));
            }
        }
    }

    pub(super) fn bridge(&mut self, a: &mut Page, id: Id) {
        a.ui.ctx().request_repaint_after(Duration::from_secs(1));
        if a.back("Bridges") {
            self.v.go(Bridges);
            return;
        }
        let (t, p) = (a.t, a.ui.painter().clone());
        let saved = self.s.connection(id);
        if let Some(c) = saved {
            let (status, color) = connection_status(c, t);
            icon(
                &p,
                source_icon(c.source),
                pos2(a.x + 21., a.y + 26.),
                40.,
                t.text,
            );
            fit(
                &p,
                a.x + 59.,
                a.y + 11.,
                &c.name,
                a.w - 245.,
                24.,
                "B",
                t.text,
            );
            p.circle_filled(pos2(a.x + 64., a.y + 43.), 4., color);
            fit(
                &p,
                a.x + 76.,
                a.y + 42.,
                &format!("{status}  ·  {}  {}", c.address, c.account),
                a.w - 255.,
                14.,
                "M",
                t.muted,
            );
            let custom = c.source == Source::Custom;
            if a.action(
                if c.enabled {
                    "Pause bridge"
                } else if custom {
                    "Enable executable"
                } else {
                    "Resume bridge"
                },
                "",
                "outline",
            ) {
                if custom && !c.enabled {
                    self.v.confirm = true;
                } else {
                    (self.send)(Command::Enable(id, !c.enabled));
                }
            }
            if self.v.bridge.connection.revision != c.revision {
                self.v.bridge.connection.revision = c.revision;
                self.v.bridge.connection.enabled = c.enabled;
            }
            a.y += 73.;
            if self.v.confirm && !c.enabled && custom {
                a.note(&c.address);
                a.y += 10.;
                a.note(if self.s.demo {
                    "Demo mode simulates this bridge without running the executable."
                } else {
                    "This executable runs with your full local user permissions and can access your files. Only enable it if you trust it."
                });
                a.y += 12.;
                if a.action("Trust and enable", "", "main") {
                    (self.send)(Command::Enable(id, true));
                    self.v.confirm = false;
                }
                if t.button(a.ui, rect(a.x, a.y, 90., 37.), "Cancel", "", "") {
                    self.v.confirm = false;
                }
                a.y += 50.;
            }
            self.v.bridge.tabs(a);
            match self.v.bridge.tab {
                Tab::Coverage => {
                    self.coverage(a, c);
                    return;
                }
                Tab::Actions | Tab::Requests => {
                    self.permissions(a, c);
                    return;
                }
                Tab::Settings => {}
            }
        } else if id == 0 {
            let source = self.v.bridge.connection.source;
            let title = if source == Source::Custom {
                "Custom bridge".to_owned()
            } else {
                format!("Connect {}", source.name())
            };
            icon(
                &p,
                source_icon(source),
                pos2(a.x + 16., a.y + 16.),
                29.,
                t.text,
            );
            label(&p, a.x + 46., a.y + 16., &title, 24., "B", t.text);
            a.y += 62.;
        } else {
            a.note("Bridge disconnected.");
            return;
        }
        if let Some(command) = self.v.bridge.edit(a, self.v.pending.is_some(), self.s.demo) {
            self.v.pending = Some(Pending::Connect(
                id,
                saved.map_or(self.s.next, |c| c.revision),
            ));
            (self.send)(command);
        }
        if id != 0 {
            a.rule();
            a.y += 18.;
            if self.v.bridge.disconnect {
                a.note(if self.s.demo {
                    "Remove this demo connection? Past deliveries remain in Events."
                } else if self.v.bridge.connection.credential.is_empty() {
                    "Remove this connection? Past deliveries remain in Events."
                } else {
                    "Remove the connection and its stored credential? Past deliveries remain in Events."
                });
                a.y += 15.;
                if a.action("Confirm disconnect", "", "outline") {
                    self.v.pending = Some(Pending::Disconnect(id));
                    (self.send)(Command::Disconnect(id));
                }
                if t.button(a.ui, rect(a.x, a.y, 90., 37.), "Cancel", "", "") {
                    self.v.bridge.disconnect = false;
                }
            } else if t.button(a.ui, rect(a.x, a.y, 165., 37.), "Disconnect bridge", "", "") {
                self.v.bridge.disconnect = true;
            }
            a.y += 48.;
        }
    }

    fn coverage(&mut self, a: &mut Page, c: &Connection) {
        let (p, t) = (a.ui.painter().clone(), a.t);
        if a.action(
            "Scan now",
            "scan",
            if c.enabled && c.status != "Scanning…" {
                "outline"
            } else {
                "off"
            },
        ) {
            (self.send)(Command::Scan(c.id));
        }
        a.subhead("Scan coverage");
        let scan = if c.last_scan == 0 {
            "No recent scan".into()
        } else {
            timestamp(c.last_scan)
        };
        a.note(&format!("{scan}   ·   Every {} min", c.interval));
        a.y += 12.;
        a.note(&c.status);
        if !c.account.is_empty() {
            a.y += 8.;
            a.note(&format!("Account   {}", c.account));
        }
        a.y += 22.;
        let now = domain::now();
        for (scope, watch) in &c.watches {
            let health = watch.health(c.interval, now);
            let (status, color) = match health {
                _ if !c.enabled => ("Paused", t.muted),
                Health::Broken => ("Three consecutive failures", t.orange),
                Health::Stale => ("Behind schedule", t.orange),
                _ if watch.incomplete() => ("Incomplete", t.orange),
                _ if watch.covered.is_empty() => ("Awaiting coverage", t.muted),
                _ => ("Up to date", t.green),
            };
            a.rule();
            fit(&p, a.x, a.y + 23., scope, a.w - 212., 15., "M", t.text);
            right(&p, a.end(), a.y + 23., status, 14., color);
            a.y += 41.;
            for &w in &watch.covered {
                a.note(&format!("Covered   {}", scan_range(w)));
                a.y += 6.;
            }
            // The normal delay until the next scheduled scan isn't a gap.
            let until = if c.enabled && health != Health::Fresh {
                now
            } else {
                watch.covered.last().map_or(0, |w| w.to)
            };
            for gap in watch.gaps(until) {
                a.note(&format!("Gap   {}", scan_range(gap)));
                a.y += 6.;
            }
            a.y += 12.;
        }
        a.subhead("Recent scans");
        if c.coverage.is_empty() {
            a.note("No scan history yet.");
        }
        for r in c.coverage.iter().rev().take(self.v.limit) {
            a.rule();
            fit(&p, a.x, a.y + 24., &r.scope, a.w - 185., 15., "M", t.text);
            right(&p, a.end(), a.y + 24., &timestamp(r.at), 13., t.muted);
            let (state, color) = if let Some(error) = &r.error {
                let status = if r.partial { "Partial" } else { "Failed" };
                (format!("{status}   ·   {error}"), t.orange)
            } else {
                (format!("Complete   ·   {} events", r.count), t.green)
            };
            a.y = para(&p, a.x, a.y + 41., a.w, &state, 14., color) + 6.;
            if let Some(w) = r.window {
                a.note(&scan_range(w));
            }
            a.y += 10.;
        }
        if c.coverage.len() > self.v.limit {
            if a.action("Earlier scans", "down", "outline") {
                self.v.limit += 100;
            }
            a.y += 43.;
        }
    }

    fn permissions(&mut self, a: &mut Page, c: &Connection) {
        let (p, t) = (a.ui.painter().clone(), a.t);
        let requests = self.v.bridge.tab == Tab::Requests;
        let kinds = if requests { &c.reads } else { &c.actions };
        a.note(if requests {
            "Control which information agents can read. Ask requires review each time."
        } else {
            "Control actions on this account. New actions require review by default."
        });
        a.y += 22.;
        if kinds.is_empty() {
            a.note("This bridge has no operations in this category.");
        }
        for kind in kinds {
            a.rule();
            let current = c.policies.get(kind).copied().unwrap_or_default();
            let control = match current {
                Policy::Never => 0,
                Policy::Ask => 1,
                Policy::Countdown(_) => 2,
                Policy::Always => 3,
            };
            let options = [
                (0, "Never", 65.),
                (1, "Ask", 52.),
                (2, "Countdown", 98.),
                (3, "Always allow", 109.),
            ];
            let choices = options.into_iter().filter(|(i, _, _)| *i != 2 || !requests);
            let selected = t.segments(a.ui, kind, a.end(), a.y + 20., control, choices);
            fit(
                &p,
                a.x,
                a.y + 26.,
                review::operation(kind),
                a.w - 348.,
                15.,
                "M",
                t.text,
            );
            let hint = if let Policy::Countdown(n) = current {
                format!("{kind}  ·  {n}s")
            } else {
                kind.clone()
            };
            fit(&p, a.x, a.y + 51., &hint, a.w - 352., 13., "R", t.muted);
            a.y += 78.;
            if let Some(choice) = selected {
                self.v.bridge.permission = None;
                match choice {
                    2 => {
                        self.v.bridge.permission = Some((kind.clone(), Policy::Countdown(0)));
                        self.v.bridge.seconds = if let Policy::Countdown(n) = current {
                            n.to_string()
                        } else {
                            "30".into()
                        };
                    }
                    3 => self.v.bridge.permission = Some((kind.clone(), Policy::Always)),
                    _ => (self.send)(Command::Policy(
                        c.id,
                        kind.clone(),
                        if choice == 0 {
                            Policy::Never
                        } else {
                            Policy::Ask
                        },
                    )),
                }
            }
            if let Some((key, policy)) = &self.v.bridge.permission
                && key == kind
            {
                let level = if *policy == Policy::Always {
                    a.note("Always allow gives agents permission to use this operation without asking for your approval.");
                    a.y += 14.;
                    Some(Policy::Always)
                } else {
                    a.note("Seconds before automatic submission  ·  1 to 3,600");
                    a.y += 13.;
                    t.input(
                        a.ui,
                        rect(a.x, a.y, 115., 46.),
                        "seconds",
                        &mut self.v.bridge.seconds,
                        "30",
                        false,
                    );
                    self.v
                        .bridge
                        .seconds
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=3600).contains(n))
                        .map(Policy::Countdown)
                };
                let title = if *policy == Policy::Always {
                    "Confirm always allow"
                } else {
                    "Save countdown"
                };
                if a.action(title, "", primary(level.is_some()))
                    && let Some(level) = level
                {
                    (self.send)(Command::Policy(c.id, kind.clone(), level));
                    self.v.bridge.permission = None;
                }
                if t.button(a.ui, rect(a.end() - 282., a.y, 85., 37.), "Cancel", "", "") {
                    self.v.bridge.permission = None;
                }
                a.y += 64.;
            }
        }
    }
}

fn scan_range(window: Window) -> String {
    let format = |at| {
        chrono::DateTime::from_timestamp(at, 0)
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    };
    format!("{} – {} UTC", format(window.from), format(window.to))
}

fn connection_status(c: &Connection, t: &Theme) -> (&'static str, Color32) {
    let now = domain::now();
    let health = |h| c.watches.values().any(|w| w.health(c.interval, now) == h);
    if !c.enabled {
        ("Paused", t.subtle)
    } else if health(Health::Broken) {
        ("Failed", t.orange)
    } else if health(Health::Stale) {
        ("Behind schedule", t.orange)
    } else if c.status.starts_with("Catching up") {
        ("Catching up", t.muted)
    } else if c.status.starts_with("Complete") {
        ("Connected", t.green)
    } else if c.status == "Scanning…" {
        ("Scanning…", t.muted)
    } else if c.status == "Ready" {
        ("Ready", t.muted)
    } else {
        ("Needs attention", t.orange)
    }
}
