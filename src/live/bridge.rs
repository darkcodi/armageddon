use super::*;
mod builtin;
mod protocol;
use crate::scans::{Health, Window};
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
    base: Option<armageddon_proto::Revision>,
    values: BTreeMap<String, String>,
    pub(super) secrets: BTreeMap<String, Zeroizing<String>>,
    copied: bool,
    advanced: bool,
    problem: Option<String>,
    queries: Vec<builtin::Query>,
}

impl BridgeEdit {
    pub fn from_connection(c: &Connection) -> Self {
        let mut edit = Self {
            connection: c.clone(),
            scopes: c.scopes.join("\n"),
            interval: c.interval.to_string(),
            ..Self::default()
        };
        if c.wire.is_none() {
            edit.load_direct();
        }
        edit
    }

    pub(super) fn create(source: Source) -> Self {
        let mut edit = Self::from_connection(&Connection {
            source,
            name: source.name().to_owned(),
            address: match source {
                Source::GitLab => "https://gitlab.com",
                Source::Slack => crate::providers::SLACK_MCP,
                Source::Sentry => "https://sentry.io",
                _ => "",
            }
            .into(),
            enabled: true,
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

    fn token_input(&mut self, a: &mut Page, credential: &str, demo: bool, stored: bool) {
        let (t, p) = (a.t, a.ui.painter().clone());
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
            } else if !stored {
                "Enter token"
            } else {
                "Leave blank to keep current token"
            })
            .show(&mut inner);
        response.state.clear_undoer();
        a.y += 99.;
    }
}

impl Desktop<'_> {
    pub(super) fn bridges(&mut self, a: &mut Page) {
        a.ui.ctx().request_repaint_after(Duration::from_secs(1));
        a.heading("Bridges", "Connect your tools and choose what to watch.");
        for source in Source::BUILT_INS {
            let saved: Vec<_> = self
                .s
                .connections
                .iter()
                .filter(|c| c.builtin() == Some(source))
                .collect();
            match saved.as_slice() {
                [] => {}
                [c] => {
                    self.saved_bridge(a, c);
                    continue;
                }
                [first, ..] => {
                    // Older workspaces can have several registrations for a provider.
                    // Keep them all manageable without repeating its setup entry.
                    let open = self.v.expanded == Some(first.id);
                    if a.row(
                        source.name(),
                        source.name(),
                        source.name(),
                        &format!("{} saved connections", saved.len()),
                        if open { "Hide" } else { "Manage" },
                        a.t.muted,
                    ) {
                        self.v.expanded = (!open).then_some(first.id);
                    }
                    if open {
                        a.x += 48.;
                        a.w -= 48.;
                        for c in saved {
                            self.saved_bridge(a, c);
                        }
                        a.x -= 48.;
                        a.w += 48.;
                    }
                    continue;
                }
            }
            if a.row(
                source.name(),
                source.name(),
                source.name(),
                description(source),
                "Connect",
                a.t.muted,
            ) {
                self.v.bridge = BridgeEdit::create(source);
                self.v.go(Bridge(0));
            }
        }
        if !self.s.demo {
            for c in self.s.connections.iter().filter(|c| c.builtin().is_none()) {
                self.saved_bridge(a, c);
            }
            if a.row(
                "custom-bridge",
                "plus",
                "Custom bridge",
                "Connect another tool using a bridge on this computer",
                "Add",
                a.t.muted,
            ) {
                self.v.bridge = BridgeEdit::protocol();
                self.v.go(Bridge(0));
            }
            let reading = self.s.old == domain::Old::Reading;
            if self.s.old != domain::Old::None
                && a.row(
                    "import",
                    "Archive",
                    "Import from v0.3.0",
                    "Workstreams, events, decisions and bridges",
                    if reading { "Importing…" } else { "Import" },
                    a.t.muted,
                )
                && !reading
            {
                (self.send)(Command::Import);
            }
        }
    }

    fn saved_bridge(&mut self, a: &mut Page, c: &Connection) {
        let source = c.builtin().unwrap_or(Source::Protocol);
        let reconnect = !self.s.demo && c.wire.is_none();
        let (status, color) = if reconnect {
            ("Reconnect", a.t.orange)
        } else {
            connection_status(c, a.t)
        };
        let detail = bridge_detail(c);
        if a.row(
            &format!("connection-{}", c.id),
            source.name(),
            &c.name,
            &detail,
            status,
            color,
        ) {
            self.open_bridge(c);
        }
    }

    pub(super) fn open_bridge(&mut self, c: &Connection) {
        self.v.bridge = BridgeEdit::from_connection(c);
        if !self.s.demo && c.wire.is_none()
            || c.wire.as_ref().is_some_and(|w| {
                w.hello
                    .as_ref()
                    .is_some_and(|h| h.state == armageddon_proto::BridgeState::NeedsSettings)
            })
        {
            self.v.bridge.tab = Tab::Settings;
        }
        self.v.go(Bridge(c.id));
    }

    pub(super) fn bridge(&mut self, a: &mut Page, id: Id) {
        a.ui.ctx().request_repaint_after(Duration::from_secs(1));
        let custom_mode = id == 0
            && self.v.bridge.connection.source == Source::Protocol
            && self.v.bridge.connection.wire.is_some();
        if a.back(if custom_mode {
            "Custom bridge"
        } else {
            "Bridges"
        }) {
            if custom_mode {
                self.v.bridge = BridgeEdit::protocol();
            } else {
                self.v.go(Bridges);
            }
            return;
        }
        let (t, p) = (a.t, a.ui.painter().clone());
        let saved = self.s.connection(id);
        let reconnect = saved.is_some_and(|c| !self.s.demo && c.wire.is_none());
        if let Some(c) = saved.filter(|_| !reconnect) {
            let (status, color) = connection_status(c, t);
            icon(
                &p,
                c.builtin().unwrap_or(Source::Protocol).name(),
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
                &format!("{status}  ·  {}", bridge_detail(c)),
                a.w - 255.,
                14.,
                "M",
                t.muted,
            );
            if a.action(
                if c.enabled {
                    "Pause bridge"
                } else {
                    "Resume bridge"
                },
                "",
                "outline",
            ) {
                (self.send)(Command::Enable(id, !c.enabled));
            }
            if self.v.bridge.connection.revision != c.revision {
                self.v.bridge.connection.revision = c.revision;
                self.v.bridge.connection.enabled = c.enabled;
            }
            a.y += 73.;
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
        } else if id == 0 || reconnect {
            let source = self.v.bridge.connection.source;
            let title = if reconnect {
                format!("Reconnect {}", source.name())
            } else if source == Source::Protocol {
                match self.v.bridge.connection.wire.as_ref().map(|w| w.mode) {
                    Some(domain::BridgeMode::Command) => "Start a program",
                    Some(domain::BridgeMode::Url) => "Connect to a running bridge",
                    _ => "Custom bridge",
                }
                .into()
            } else {
                format!("Connect {}", source.name())
            };
            icon(&p, source.name(), pos2(a.x + 16., a.y + 16.), 29., t.text);
            label(&p, a.x + 46., a.y + 16., &title, 24., "B", t.text);
            a.y += 62.;
        } else {
            a.note("Bridge disconnected.");
            return;
        }
        let command = if self.v.bridge.connection.builtin().is_some() {
            self.v
                .bridge
                .edit(a, saved, self.v.pending.is_some(), self.s.demo)
        } else if let Some(c) = saved {
            self.v.bridge.settings(a, c)
        } else {
            self.v.bridge.register(a, self.v.pending.is_some())
        };
        if let Some(command) = command {
            if !matches!(command, Command::BridgeSettings(..)) {
                self.v.pending = Some(Pending::Connect(
                    id,
                    if reconnect {
                        self.s.next
                    } else {
                        saved.map_or(self.s.next, |c| c.revision)
                    },
                ));
            }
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
            if c.enabled && c.status != "Scanning…" && c.wire.as_ref().is_none_or(|w| w.online) {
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
            let health = c.watch_health(scope, watch, now);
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

fn description(source: Source) -> &'static str {
    match source {
        Source::GitLab => "Merge requests, reviews and project activity",
        Source::Slack => "Channels, mentions and DMs via Claude Code",
        Source::Jira => "Assigned and watched issues, projects",
        Source::Sentry => "Assigned issues and project errors",
        Source::Splunk => "Searches, triggered alerts and log records",
        _ => "Custom bridge",
    }
}

fn bridge_detail(c: &Connection) -> String {
    let Some(w) = c.wire.as_ref() else {
        return c.address.clone();
    };
    match w.mode {
        domain::BridgeMode::Builtin(source) => {
            let site = w
                .settings
                .as_ref()
                .and_then(|s| {
                    s.values
                        .iter()
                        .find(|(k, _)| matches!(k.as_str(), "base_url" | "site"))
                })
                .and_then(|(_, v)| v.as_str());
            let account = w
                .hello
                .as_ref()
                .and_then(|h| h.account.as_ref())
                .and_then(|a| a.display_name.as_deref().or(a.name.as_deref()));
            if site.is_none() && account.is_none() && c.name == source.name() {
                return description(source).into();
            }
            [
                (c.name != source.name()).then(|| source.name()),
                site,
                account,
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("  ·  ")
        }
        domain::BridgeMode::Command => "Custom bridge  ·  Managed by Armageddon".into(),
        domain::BridgeMode::Url => format!("Custom bridge  ·  {}", c.address),
    }
}

/// Only a bridge with its own token can have that refused. Slack depends on Claude Code,
/// and a custom bridge can miss any setting.
fn signs_in(c: &Connection) -> bool {
    c.builtin().is_some_and(Source::needs_token)
}

fn connection_status(c: &Connection, t: &Theme) -> (&'static str, Color32) {
    match c.condition(domain::now()) {
        Condition::Paused => ("Paused", t.subtle),
        Condition::Starting => ("Starting…", t.muted),
        Condition::Offline => ("Offline", t.orange),
        Condition::NeedsSettings if signs_in(c) => ("Can’t sign in", t.orange),
        Condition::Failed => ("Failed", t.orange),
        Condition::Behind => ("Behind schedule", t.orange),
        Condition::CatchingUp => ("Catching up", t.muted),
        Condition::Scanning => ("Scanning…", t.muted),
        Condition::Connected => ("Connected", t.green),
        Condition::Ready => ("Ready", t.muted),
        Condition::Reconnect
        | Condition::OtherAccount
        | Condition::NeedsSettings
        | Condition::Limited
        | Condition::Attention => ("Needs attention", t.orange),
    }
}

/// The words around a bridge's name in the sidebar while something is wrong with it.
pub(super) fn trouble(c: &Connection) -> Option<(&'static str, &'static str)> {
    Some(match c.condition(domain::now()) {
        Condition::Reconnect => ("Reconnect ", ""),
        Condition::Offline => ("", " is offline"),
        Condition::NeedsSettings if signs_in(c) => ("", " can’t sign in"),
        Condition::Failed | Condition::Behind => ("", " is behind"),
        Condition::OtherAccount | Condition::NeedsSettings | Condition::Attention => {
            ("", " needs attention")
        }
        _ => return None,
    })
}
