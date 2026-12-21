use super::*;
use std::collections::HashSet;

// The bridge's settings identify a project, a channel ID or a named SPL query.
// The query text is part of the key so changing it never reuses unrelated scans.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Watch {
    pub value: String,
    pub spl: String,
}

impl Watch {
    pub fn new(value: &str) -> Self {
        Self {
            value: value.into(),
            ..Default::default()
        }
    }

    pub fn query(name: &str, spl: &str) -> Self {
        Self {
            value: name.into(),
            spl: spl.into(),
        }
    }

    pub(super) fn normalize(&mut self, source: Source) {
        self.value = self.value.trim().to_owned();
        self.spl = self.spl.trim().to_owned();
        if source == Source::Jira {
            self.value.make_ascii_uppercase();
        }
    }

    pub(super) fn empty(&self) -> bool {
        self.value.is_empty() && self.spl.is_empty()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Source {
    GitLab,
    Slack,
    Jira,
    Sentry,
    Splunk,
    #[default]
    Custom,
}

impl Source {
    pub fn title(self) -> &'static str {
        match self {
            Self::GitLab => "GitLab",
            Self::Slack => "Slack",
            Self::Jira => "Jira",
            Self::Sentry => "Sentry",
            Self::Splunk => "Splunk",
            Self::Custom => "Custom",
        }
    }

    // Match the built-in bridges' project and channel validators.
    fn problem(self, watch: &Watch) -> Option<&'static str> {
        let v = watch.value.as_str();
        let valid = match self {
            Self::GitLab => {
                v.len() <= 192
                    && v.contains('/')
                    && v.split('/').all(|part| {
                        !part.bytes().all(|c| c == b'.')
                            && part
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
                    })
            }
            Self::Slack => {
                (9..=20).contains(&v.len())
                    && v.starts_with(['C', 'G'])
                    && v.bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            }
            Self::Jira => {
                (2..=32).contains(&v.len())
                    && v.as_bytes()[0].is_ascii_uppercase()
                    && v.bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            }
            Self::Sentry => {
                !v.bytes().all(|c| c.is_ascii_digit())
                    && v.len() <= 100
                    && v.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
            }
            Self::Splunk => {
                if watch.spl.is_empty() || watch.spl.chars().count() > 4096 {
                    return Some("Enter an SPL query of up to 4,096 characters.");
                }
                !v.is_empty()
                    && v.len() <= 64
                    && !v.starts_with('-')
                    && v.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            }
            Self::Custom => return None,
        };
        if valid {
            return None;
        }
        Some(match self {
            Self::GitLab => "Enter a project path such as group/project.",
            Self::Slack => "Enter a Slack channel ID such as C06NKSERR6V.",
            Self::Jira => "Enter a project key such as PAY.",
            Self::Sentry => "Enter a project slug such as payments-api.",
            Self::Splunk => "Enter a query name such as checkout-errors.",
            Self::Custom => unreachable!(),
        })
    }
}

impl Settings {
    // Account scopes come from the bridge itself, independently of the optional list.
    pub(super) fn targets(&self, account: Option<&str>) -> Vec<Watch> {
        let mut targets = Vec::new();
        let account = account.unwrap_or("me");
        match self.source {
            Source::GitLab => {
                targets.push(Watch::new("My merge requests"));
                targets.push(Watch::new(&format!("Reviews for {account}")));
            }
            Source::Jira => {
                targets.push(Watch::new("Assigned to me"));
                targets.push(Watch::new("Issues I watch"));
            }
            Source::Sentry => targets.push(Watch::new("Assigned to me")),
            Source::Slack => {
                if self.mentions {
                    targets.push(Watch::new(&format!("Mentions of {account}")));
                }
                if self.dms {
                    targets.push(Watch::new("Direct messages"));
                }
            }
            _ => {}
        }
        targets.extend_from_slice(&self.watches);
        targets
    }

    pub(super) fn watch_editor(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        x: f32,
        mut y: f32,
        w: f32,
    ) -> (f32, bool) {
        let p = &ui.painter().clone();
        let (title, add, hint, note) = match self.source {
            Source::GitLab => (
                "Projects to watch",
                "Add project",
                "group/project",
                "Your merge requests and reviews are watched across all projects.",
            ),
            Source::Slack => (
                "Channels to watch",
                "Add channel",
                "C06NKSERR6V",
                "Find the channel ID at the bottom of its details in Slack.",
            ),
            Source::Jira => (
                "Projects to watch",
                "Add project",
                "PAY",
                "Assigned and watched issues are included across all projects.",
            ),
            Source::Sentry => (
                "Projects to watch",
                "Add project",
                "payments-api",
                "Issues assigned to you are included across all projects.",
            ),
            Source::Splunk => (
                "Queries to watch",
                "Add query",
                "Query name",
                "Enter a name and an SPL search for each query.",
            ),
            Source::Custom => unreachable!(),
        };
        let limit = match self.source {
            Source::Slack => 50,
            Source::Splunk => 10,
            _ => usize::MAX,
        };
        label(p, x, y + 12., title, 15., "M", t.text);
        label(p, x, y + 37., note, 14., "R", t.muted);
        let added = t.button(
            ui,
            rect(x + w - 139., y, 139., 36.),
            add,
            "plus",
            if self.watches.len() < limit {
                "outline"
            } else {
                "off"
            },
        );
        if added {
            self.watches.push(Watch::default());
        }
        y += 58.;
        let mut valid = true;
        let mut seen = HashSet::new();
        let mut remove = None;
        let count = self.watches.len();
        for (i, watch) in self.watches.iter_mut().enumerate() {
            let width = match self.source {
                Source::Splunk => 190.,
                Source::Slack => w - 175.,
                _ => w - 46.,
            };
            let field = t.input(
                ui,
                rect(x, y, width, 46.),
                &format!("watch-{i}"),
                &mut watch.value,
                hint,
                false,
            );
            if added && i + 1 == count {
                field.request_focus();
                field.scroll_to_me(None);
            }
            if self.source == Source::Slack
                && let Some(name) = samples::channel_name(self.config.trim(), watch.value.trim())
            {
                label(p, x + width + 16., y + 23., name, 14., "M", t.muted);
            }
            if self.source == Source::Splunk {
                t.input(
                    ui,
                    rect(x + width + 10., y, w - width - 56., 46.),
                    &format!("spl-{i}"),
                    &mut watch.spl,
                    "index=app level=ERROR",
                    false,
                );
            }
            let r = rect(x + w - 36., y + 5., 36., 36.);
            let button = ui
                .interact(r, ui.scope_id().with(("remove-watch", i)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Remove");
            if button.hovered() || button.has_focus() {
                p.rect_filled(r, 8, t.hover);
            }
            for sign in [-1., 1.] {
                let d = vec2(5., sign * 5.);
                p.line_segment([r.center() - d, r.center() + d], (1.7, t.muted));
            }
            if button.clicked() {
                remove = Some(i);
            }
            y += 55.;
            let mut item = watch.clone();
            item.normalize(self.source);
            if item.empty() {
                continue;
            }
            let problem = self
                .source
                .problem(&item)
                .or_else(|| (!seen.insert(item.value)).then_some("Already in the list."));
            if let Some(message) = problem {
                valid = false;
                label(p, x, y + 7., message, 14., "R", t.orange);
                y += 27.;
            }
        }
        if let Some(i) = remove {
            self.watches.remove(i);
        }
        if self.source == Source::Slack {
            for (dx, name, enabled) in [
                (0., "Watch my mentions", &mut self.mentions),
                (w / 2., "Watch my direct messages", &mut self.dms),
            ] {
                let left = x + dx;
                if t.hit(ui, rect(left - 8., y + 1., w / 2. - 8., 38.), name) {
                    *enabled = !*enabled;
                }
                let track = rect(left, y + 10., 34., 20.);
                p.rect_filled(track, 10, if *enabled { t.orange } else { t.subtle });
                p.circle_filled(
                    pos2(left + if *enabled { 24. } else { 10. }, y + 20.),
                    7.,
                    Color32::WHITE,
                );
                label(p, left + 44., y + 20., name, 15., "R", t.ink);
            }
            y += 41.;
        }
        (y + 17., valid)
    }
}
