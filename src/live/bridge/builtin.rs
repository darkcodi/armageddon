//! A provider-specific editor for both first connection and later SDK settings.
use super::*;
use crate::providers;
use armageddon_proto::{Secret, SettingsGet, SettingsPut};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Query {
    name: String,
    search: String,
    limits: [String; 4],
}

const INTERVAL: &str = "Scan interval  ·  1 to 60 minutes";
const LIMITS: [&str; 4] = ["max_lines", "min_count", "max_count", "bucket_minutes"];

impl Query {
    fn load(value: &Value) -> Self {
        Self {
            name: value["name"].as_str().unwrap_or_default().into(),
            search: value["query"].as_str().unwrap_or_default().into(),
            limits: LIMITS.map(|key| {
                value[key]
                    .as_u64()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            }),
        }
    }

    fn value(&self) -> Result<Value, String> {
        let mut value = json!({"name": self.name.trim(), "query": self.search.trim()});
        for (key, field) in LIMITS.into_iter().zip(&self.limits) {
            if !field.trim().is_empty() {
                value[key] = json!(number(field, key)?);
            }
        }
        Ok(value)
    }
}

fn number(field: &str, key: &str) -> Result<u32, String> {
    field
        .trim()
        .parse()
        .map_err(|_| format!("Enter a whole number for {}.", key.replace('_', " ")))
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn toggle(a: &mut Page, title: &str, value: &mut bool) {
    label(a.ui.painter(), a.x, a.y + 19., title, 15., "M", a.t.text);
    if let Some(on) = a.t.segments(
        a.ui,
        title,
        a.end(),
        a.y,
        *value,
        [(false, "Off", 62.), (true, "On", 62.)].into_iter(),
    ) {
        *value = on;
    }
    a.y += 50.;
}

fn compact(a: &mut Page, title: &str, value: &mut String, hint: &str) {
    label(a.ui.painter(), a.x, a.y + 23., title, 15., "M", a.t.text);
    a.t.input(
        a.ui,
        rect(a.end() - 100., a.y, 100., 46.),
        title,
        value,
        hint,
        false,
    );
    a.y += 60.;
}

/// Whether this is a connection from an earlier version, which gets a process of its own.
fn reconnects(saved: Option<&Connection>, demo: bool) -> bool {
    !demo && saved.is_some_and(|c| c.wire.is_none())
}

impl BridgeEdit {
    /// How far back to import and how often to scan, next to each other on the connection form.
    fn look_back(&mut self, a: &mut Page, host: Host) {
        let (x, y, w) = (a.x, a.y, a.w);
        a.w = (w - 22.) / 2.;
        let name = "Import history";
        label(a.ui.painter(), x, y + 10., name, 15., "M", a.t.text);
        let r = rect(x, y + 31., a.w, 46.);
        let choices = &Lookback::CHOICES;
        if let Some(back) = date::period(a.ui, a.t, r, name, Some(self.history), choices, None) {
            self.history = back;
        }
        a.x += a.w + 22.;
        a.field(INTERVAL, &mut self.interval, "5", 46.);
        (a.x, a.y, a.w) = (x, y + 86., w);
        a.note(match host {
            Host::Settings | Host::Setup { first: false } => {
                "Past events are searchable. Only new activity goes to the Sorting Hat automatically."
            }
            Host::Setup { first: true } => {
                "Past events are searchable. Automatic sorting starts when you finish setup."
            }
        });
        a.y += 15.;
    }

    pub(super) fn load_direct(&mut self) {
        let c = &mut self.connection;
        if c.source == Source::Sentry && c.id != 0 {
            let (base, org) = providers::sentry_address(&c.address);
            self.values.insert("organization".into(), org.into());
            c.address = base.into();
        }
        if c.source == Source::Splunk {
            self.queries = c
                .scopes
                .iter()
                .map(|s| {
                    let (name, search) = s.split_once('=').unwrap_or(("", s));
                    Query {
                        name: name.into(),
                        search: search.into(),
                        ..Default::default()
                    }
                })
                .collect();
        }
    }

    fn load_settings(&mut self, source: Source, settings: &SettingsGet) {
        if self.base.as_ref() == Some(&settings.revision) {
            return;
        }
        self.base = Some(settings.revision.clone());
        zeroize::Zeroize::zeroize(&mut *self.secret);
        self.values.clear();
        let get = |key: &str| {
            settings
                .values
                .iter()
                .find(|(k, _)| k.as_str() == key)
                .map_or(&Value::Null, |(_, v)| v)
        };
        let list = |key| {
            get(key)
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let c = &mut self.connection;
        c.address = get(if source == Source::Jira {
            "site"
        } else {
            "base_url"
        })
        .as_str()
        .unwrap_or(match source {
            Source::GitLab => "https://gitlab.com",
            Source::Sentry => "https://sentry.io",
            _ => "",
        })
        .into();
        c.username = get("email").as_str().unwrap_or_default().into();
        c.mentions = get("watch_mentions") == true;
        c.dms = get("watch_dms") == true;
        self.scopes = list(if source == Source::Slack {
            "channels"
        } else {
            "projects"
        });
        self.queries = get("queries")
            .as_array()
            .into_iter()
            .flatten()
            .map(Query::load)
            .collect();
        for key in ["organization", "claude_path"] {
            self.values
                .insert(key.into(), get(key).as_str().unwrap_or_default().into());
        }
        for key in ["environments", "alert_owners"] {
            self.values.insert(key.into(), list(key));
        }
        let schema = providers::schema(source).unwrap_or_default();
        let numeric = |key: &str| {
            get(key)
                .as_u64()
                .or_else(|| schema["properties"][key]["default"].as_u64())
                .map(|n| n.to_string())
                .unwrap_or_default()
        };
        self.interval = numeric("interval_minutes");
        self.values.insert(
            "request_budget_per_min".into(),
            numeric("request_budget_per_min"),
        );
    }

    fn put(&self, source: Source, saved: Option<&SettingsGet>) -> Result<SettingsPut, String> {
        let c = &self.connection;
        let mut put = SettingsPut {
            base_revision: match saved {
                Some(s) => s.revision.clone(),
                None => "r0".parse().map_err(|_| "Invalid settings revision")?,
            },
            values: saved.map(|s| s.values.clone()).unwrap_or_default(),
            secrets: Default::default(),
        };
        let mut set = |key: &str, value: Value| -> Result<(), String> {
            let k = key.parse().map_err(|_| "Invalid settings field")?;
            if value.is_null() || value == "" {
                put.values.remove(&k);
            } else {
                put.values.insert(k, value);
            }
            Ok(())
        };
        let field = |key: &str| self.values.get(key).map_or("", |v| v.trim());
        set(
            "interval_minutes",
            json!(number(&self.interval, "scan interval")?),
        )?;
        if source == Source::Slack {
            set("watch_mentions", json!(c.mentions))?;
            set("watch_dms", json!(c.dms))?;
            set("channels", json!(lines(&self.scopes)))?;
            set("claude_path", json!(field("claude_path")))?;
        } else {
            set(
                if source == Source::Jira {
                    "site"
                } else {
                    "base_url"
                },
                json!(c.address.trim()),
            )?;
            if source == Source::Jira {
                set("email", json!(c.username.trim()))?;
            }
            if source == Source::Sentry {
                set("organization", json!(field("organization")))?;
                set("environments", json!(lines(field("environments"))))?;
            }
            if source == Source::Splunk {
                let queries = self
                    .queries
                    .iter()
                    .map(Query::value)
                    .collect::<Result<Vec<_>, _>>()?;
                set("queries", Value::Array(queries))?;
                set("alert_owners", json!(lines(field("alert_owners"))))?;
            } else {
                set("projects", json!(lines(&self.scopes)))?;
            }
            let budget = field("request_budget_per_min");
            set(
                "request_budget_per_min",
                if budget.is_empty() {
                    Value::Null
                } else {
                    json!(number(budget, "request limit")?)
                },
            )?;
            if !self.secret.trim().is_empty() {
                let key = providers::token_field(source)
                    .parse()
                    .map_err(|_| "Invalid token field")?;
                put.secrets
                    .insert(key, Some(Secret::new(self.secret.trim())));
            }
        }
        Ok(put)
    }

    fn queries(&mut self, a: &mut Page) {
        let mut remove = None;
        for (i, q) in self.queries.iter_mut().enumerate() {
            a.rule();
            a.y += 12.;
            if a.t.button(
                a.ui,
                rect(a.end() - 150., a.y + 35., 150., BTN_MD),
                &format!("Remove search {}", i + 1),
                None,
                ButtonStyle::Ghost,
            ) {
                remove = Some(i);
            }
            let width = a.w;
            a.w -= 170.;
            a.field(
                &format!("Search {} · Name", i + 1),
                &mut q.name,
                "checkout-errors",
                46.,
            );
            a.w = width;
            a.field(
                &format!("Search {} · SPL", i + 1),
                &mut q.search,
                "index=app service=checkout level=ERROR",
                74.,
            );
            if self.advanced {
                for (j, (name, default)) in [
                    ("Lines per scan", "50"),
                    ("Minimum count", "Optional"),
                    ("Maximum count", "Optional"),
                    ("Bucket in minutes", "5"),
                ]
                .into_iter()
                .enumerate()
                {
                    compact(
                        a,
                        &format!("Search {} · {name}", i + 1),
                        &mut q.limits[j],
                        default,
                    );
                }
            }
        }
        if let Some(i) = remove {
            self.queries.remove(i);
        }
        if self.queries.len() < splunk_bridge::settings::MAX_QUERIES {
            if a.t.button(
                a.ui,
                rect(a.x, a.y, 150., BTN_MD),
                "Add search",
                Some(Icon::Plus),
                ButtonStyle::Secondary,
            ) {
                self.queries.push(Query::default());
            }
            a.y += 53.;
        }
        a.field(
            "Alert owners  ·  One Splunk username per line",
            self.values.entry("alert_owners".into()).or_default(),
            "Optional",
            72.,
        );
    }

    /// The form of a built-in bridge in Settings, with its button.
    pub(in crate::live) fn edit(
        &mut self,
        a: &mut Page,
        saved: Option<&Connection>,
        busy: bool,
        demo: bool,
    ) -> Option<Command> {
        self.fields(a, saved, demo, Host::Settings)?;
        if let Some(problem) = &self.problem {
            a.note(problem);
            a.y += 12.;
        }
        let reconnect = reconnects(saved, demo);
        let button = if reconnect {
            "Reconnect and scan"
        } else if saved.is_some() {
            "Save changes"
        } else {
            "Connect and scan"
        };
        if (saved.is_none() || reconnect) && !demo {
            let (p, y) = (a.ui.painter(), a.y + BTN_MD / 2.);
            let width = a.w - a.action_width(button, None) - 16.;
            let text = "Actions need your approval by default.";
            fit(p, a.x, y, text, width, 15., "R", a.t.muted);
        }
        let ready = !busy && self.is_complete(demo);
        let save = a.action(button, None, primary(ready));
        a.y += 57.;
        save.then(|| self.command(saved, demo, Host::Settings))?
    }

    /// The fields of a built-in bridge. None while there is nothing to fill in.
    pub(in crate::live) fn fields(
        &mut self,
        a: &mut Page,
        saved: Option<&Connection>,
        demo: bool,
        host: Host,
    ) -> Option<()> {
        let source = self.connection.builtin()?;
        let wire = saved.and_then(|c| c.wire.as_deref());
        let settings = wire.and_then(|w| w.settings.as_ref());
        let reconnect = reconnects(saved, demo);
        let connects = saved.is_none() || reconnect || host != Host::Settings;
        // The setup says by itself what is wrong with a connection.
        if let (Some(c), Some(w)) = (saved.filter(|_| host == Host::Settings), wire) {
            if !c.enabled {
                a.note("Resume this bridge to edit its settings.");
                return None;
            }
            if !w.online || c.status != "Ready" {
                a.note(&c.status);
                a.y += 14.;
            }
            if !w.online {
                return None;
            }
            if settings.is_none() {
                a.note("Loading settings…");
                return None;
            }
        }
        if let Some(settings) = settings {
            self.load_settings(source, settings);
        }
        if reconnect {
            a.note("Review your settings to run this bridge as a separate process. Past events stay in your workspace. Permissions start at Ask.");
            a.y += 18.;
        }
        let stored = if let Some(s) = settings {
            s.secrets_set
                .iter()
                .any(|k| k.as_str() == providers::token_field(source))
        } else {
            reconnect && saved.is_some_and(|c| !c.credential.is_empty())
        };
        self.stored = stored;
        if demo || reconnect {
            a.field(
                "Connection name",
                &mut self.connection.name,
                source.name(),
                46.,
            );
        }
        let (address, credential, watch, hint, help) = match source {
            Source::GitLab => (
                "https://gitlab.com",
                "Personal access token",
                "Projects",
                "group/project",
                "Your merge requests and reviews are included across projects.",
            ),
            Source::Jira => (
                "https://company.atlassian.net",
                "API token",
                "Project keys",
                "PAY",
                "Assigned and watched issues are included across projects.",
            ),
            Source::Slack => (
                "",
                "",
                "Channel IDs",
                "C06NKSERR6V",
                "Find channel IDs in Slack channel details.",
            ),
            Source::Sentry => (
                "https://sentry.io",
                "Auth token",
                "Project slugs",
                "payments-api",
                "Assigned issues are included across projects.",
            ),
            Source::Splunk => ("https://logs.company.com:8089", "Bearer token", "", "", ""),
            _ => return None,
        };
        if source == Source::Slack {
            a.note(if demo {
                "The demo simulates Slack without running Claude Code."
            } else {
                "Sign in to Claude Code and connect Slack in Claude.ai Settings → Connectors."
            });
            a.y += 18.;
            toggle(a, "Mentions", &mut self.connection.mentions);
            toggle(a, "Direct messages", &mut self.connection.dms);
        } else {
            let address_title = match source {
                Source::Jira => "Jira Cloud site",
                Source::Splunk => "Splunk REST API address",
                _ => "Workspace address",
            };
            if demo && saved.is_some() {
                a.note(&saved?.address);
                a.y += 18.;
            } else if matches!(source, Source::Sentry | Source::Jira) {
                let (x, y, w) = (a.x, a.y, a.w);
                a.w = (w - 22.) / 2.;
                a.field(address_title, &mut self.connection.address, address, 46.);
                a.x += a.w + 22.;
                a.y = y;
                if source == Source::Jira {
                    a.field(
                        "Jira email",
                        &mut self.connection.username,
                        "you@company.com",
                        46.,
                    );
                } else {
                    a.field(
                        "Organization slug",
                        self.values.entry("organization".into()).or_default(),
                        "acme",
                        46.,
                    );
                }
                a.x = x;
                a.w = w;
            } else {
                a.field(address_title, &mut self.connection.address, address, 46.);
            }
            self.token_input(a, credential, demo, stored);
        }
        if source == Source::Splunk && !demo {
            a.note("Add a read-only search or list the users whose triggered alerts you want to watch.");
            a.y += 14.;
            self.queries(a);
        } else {
            a.note(if source == Source::Splunk {
                "Use name=query for each search."
            } else {
                help
            });
            a.y += 12.;
            let watch = if source == Source::Splunk {
                "Named queries"
            } else {
                watch
            };
            a.field(
                &format!("{watch}  ·  One per line"),
                &mut self.scopes,
                hint,
                80.,
            );
        }
        if connects {
            self.look_back(a, host);
        } else {
            compact(a, INTERVAL, &mut self.interval, "5");
        }
        if !demo {
            let title = if self.advanced {
                "Hide advanced settings"
            } else {
                "Advanced settings"
            };
            if a.t.ghost_button(
                a.ui,
                a.x,
                a.y,
                BTN_MD,
                title,
                Some(if self.advanced { Icon::Up } else { Icon::Down }),
            ) {
                self.advanced = !self.advanced;
            }
            a.y += 48.;
            if self.advanced {
                if saved.is_none() {
                    a.field(
                        "Connection name",
                        &mut self.connection.name,
                        source.name(),
                        46.,
                    );
                }
                if source == Source::Slack {
                    a.field(
                        "Claude Code executable",
                        self.values.entry("claude_path".into()).or_default(),
                        "Detect automatically",
                        46.,
                    );
                } else {
                    if source == Source::Sentry {
                        a.field(
                            "Environments  ·  One per line",
                            self.values.entry("environments".into()).or_default(),
                            "All environments",
                            72.,
                        );
                    }
                    compact(
                        a,
                        "Request limit per minute",
                        self.values
                            .entry("request_budget_per_min".into())
                            .or_default(),
                        "Default",
                    );
                    if source == Source::Splunk {
                        a.note("For count alerts, leave Lines per scan blank and set a minimum or maximum above.");
                        a.y += 12.;
                    }
                }
            }
            if !connects || saved.is_some_and(|c| !c.policies.is_empty()) {
                a.note(
                    "Saving resets permissions and invalidates pending approvals for this bridge.",
                );
                a.y += 16.;
            }
        }
        Some(())
    }

    /// What is wrong with what was typed.
    pub(in crate::live) fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Whether every field that has to be filled in is.
    pub(in crate::live) fn is_complete(&self, demo: bool) -> bool {
        let Some(source) = self.connection.builtin() else {
            return false;
        };
        !self.connection.name.trim().is_empty()
            && (source == Source::Slack
                || !self.connection.address.trim().is_empty()
                    && (demo || self.stored || !self.secret.trim().is_empty()))
            && (source != Source::Jira || !self.connection.username.trim().is_empty())
            && (source != Source::Sentry
                || self
                    .values
                    .get("organization")
                    .is_some_and(|s| !s.trim().is_empty()))
            && self
                .interval
                .trim()
                .parse::<u32>()
                .is_ok_and(|n| (1..=60).contains(&n))
    }

    /// What the form asks for. In the setup, a bridge that was connected before is connected
    /// again, which keeps its ID and can reach further back. Elsewhere, its settings are saved.
    pub(in crate::live) fn command(
        &mut self,
        saved: Option<&Connection>,
        demo: bool,
        host: Host,
    ) -> Option<Command> {
        let source = self.connection.builtin()?;
        let wire = saved.and_then(|c| c.wire.as_deref());
        let settings = wire.and_then(|w| w.settings.as_ref());
        let reconnect = reconnects(saved, demo);
        let connects = saved.is_none() || reconnect || host != Host::Settings;
        self.problem = None;
        if demo {
            let mut c = self.connection.clone();
            c.interval = self.interval.trim().parse().unwrap_or_default();
            c.scopes = lines(&self.scopes);
            c.history.wanted = self.history;
            if source == Source::Sentry {
                c.address = format!(
                    "{}/{}",
                    c.address.trim_end_matches('/'),
                    self.values.get("organization")?.trim()
                );
            }
            return Some(Command::Connect {
                connection: Box::new(c),
                secret: String::new(),
            });
        }
        let put = match self.put(source, settings).and_then(|put| {
            if let Some(saved) = settings {
                providers::validate_edit(source, saved, &put)?;
            } else {
                providers::validate(source, &providers::values(&put))?;
            }
            Ok(put)
        }) {
            Ok(put) => Box::new(put),
            Err(e) => {
                self.problem = Some(e);
                return None;
            }
        };
        if let Some(c) = saved.filter(|_| !connects) {
            zeroize::Zeroize::zeroize(&mut *self.secret);
            return Some(Command::BridgeSettings(c.id, c.revision, put));
        }
        Some(Command::ConnectBuiltin {
            source,
            name: self.connection.name.trim().into(),
            previous: saved.filter(|_| reconnect).map(|c| (c.id, c.revision)),
            settings: put,
            history: self.history,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_settings_round_trip_all_provider_fields_without_reentering_tokens() {
        for (source, values) in [
            (
                Source::GitLab,
                json!({"base_url":"https://gitlab.com","projects":["group/repo"],"request_budget_per_min":240,"interval_minutes":3}),
            ),
            (
                Source::Slack,
                json!({"channels":["C06NKSERR6V"],"watch_mentions":false,"watch_dms":true,"claude_path":"/opt/claude","interval_minutes":4}),
            ),
            (
                Source::Jira,
                json!({"site":"https://team.atlassian.net","email":"user@example.com","projects":["PROJ"],"request_budget_per_min":90,"interval_minutes":5}),
            ),
            (
                Source::Sentry,
                json!({"base_url":"https://sentry.io","organization":"team","environments":["prod","dev"],"projects":["api"],"request_budget_per_min":180,"interval_minutes":6}),
            ),
            (
                Source::Splunk,
                json!({"base_url":"https://logs.example.com:8089","queries":[{"name":"errors","query":"index=app level=ERROR","max_lines":70},{"name":"quiet","query":"index=app","min_count":1,"max_count":300,"bucket_minutes":10}],"alert_owners":["team"],"request_budget_per_min":150,"interval_minutes":7}),
            ),
        ] {
            let secrets: Vec<_> = source
                .needs_token()
                .then(|| providers::token_field(source))
                .into_iter()
                .collect();
            let saved: SettingsGet = serde_json::from_value(
                json!({"revision":"r4","values":values,"secrets_set":secrets}),
            )
            .unwrap();
            let mut form = BridgeEdit::create(source);
            form.load_settings(source, &saved);
            let put = form.put(source, Some(&saved)).unwrap();
            assert_eq!(put.values, saved.values, "{source:?}");
            assert_eq!(put.base_revision, saved.revision);
            assert!(put.secrets.is_empty());
            providers::validate_edit(source, &saved, &put).unwrap();
        }
    }

    #[test]
    fn reconnect_preserves_sentry_organization_and_spl_queries_containing_equals() {
        let mut c = Connection {
            id: 10,
            source: Source::Sentry,
            address: "https://sentry.io/team/".into(),
            interval: 5,
            scopes: vec!["web".into()],
            ..Default::default()
        };
        let edit = BridgeEdit::from_connection(&c);
        let values = providers::values(&edit.put(c.source, None).unwrap());
        assert_eq!(values["base_url"], "https://sentry.io");
        assert_eq!(values["organization"], "team");
        assert!(providers::same_destination(&c, &values));
        c.source = Source::Splunk;
        c.scopes = vec!["app=index=prod service=checkout".into()];
        let edit = BridgeEdit::from_connection(&c);
        let values = providers::values(&edit.put(c.source, None).unwrap());
        assert_eq!(
            values["queries"],
            json!([{"name":"app","query":"index=prod service=checkout"}])
        );
    }
}
