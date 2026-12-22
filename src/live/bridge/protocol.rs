//! Protocol registration and the form derived from a bridge's Hello.
//! Only the coordinator talks to the bridge or the credential store.
use super::*;
use armageddon_proto::{
    SettingsPut, SettingsSchema,
    settings::{SettingKind, StringFormat},
};
use domain::{BridgeMode, Registration};
use serde_json::Value;

impl BridgeEdit {
    pub(in crate::live) fn protocol() -> Self {
        Self {
            connection: Connection {
                source: Source::Protocol,
                enabled: true,
                ..Default::default()
            },
            tab: Tab::Settings,
            ..Default::default()
        }
    }

    pub(super) fn register(&mut self, a: &mut Page, busy: bool) -> Option<Command> {
        let c = &mut self.connection;
        let Some(w) = &c.wire else {
            a.note("Choose a bundled bridge or connect an independent bridge on this computer.");
            a.y += 16.;
            for (mode, glyph, title, detail) in Source::BUILT_INS
                .into_iter()
                .map(|s| {
                    (
                        BridgeMode::Builtin(s),
                        s.name(),
                        s.name(),
                        "Run as a separate process managed by Armageddon",
                    )
                })
                .chain([
                    (
                        BridgeMode::Command,
                        "plus",
                        "Local command",
                        "Start a trusted executable when Armageddon opens",
                    ),
                    (
                        BridgeMode::Url,
                        "plus",
                        "Loopback URL",
                        "Connect a bridge you run separately",
                    ),
                ])
            {
                if a.row(title, glyph, title, detail, "Select", a.t.muted) {
                    c.wire = Some(Box::new(Registration {
                        mode,
                        ..Default::default()
                    }));
                    if let BridgeMode::Builtin(source) = mode {
                        c.name = source.name().into();
                        c.address = format!("Bundled · {}", source.name());
                    }
                    if mode == BridgeMode::Url {
                        self.secret = crate::backend::protocol::token().unwrap_or_default();
                    }
                }
            }
            return None;
        };
        a.field("Connection name", &mut c.name, "Team workspace", 46.);
        match w.mode {
            BridgeMode::Builtin(source) => {
                let name = source.name();
                a.note(&format!("Armageddon will start the bundled {name} bridge. Configure it after registration."));
            }
            BridgeMode::Command => {
                a.field(
                    "Command",
                    &mut c.address,
                    "/absolute/path/to/bridge --option",
                    46.,
                );
                a.note("Armageddon starts this program with your permissions. Use a trusted executable. Keep secrets out of arguments.");
            }
            BridgeMode::Url => {
                a.field("Bridge URL", &mut c.address, "http://127.0.0.1:49000", 46.);
                a.note("Copy the token before registering. Give it only to this bridge. Set its coordinator URL to http://127.0.0.1:47821. Settings will show the bridge ID.");
                a.y += 14.;
                if a.action(
                    if self.copied {
                        "Copy token again"
                    } else {
                        "Copy bridge token"
                    },
                    "",
                    "outline",
                ) {
                    a.ui.ctx().copy_text(self.secret.to_string());
                    self.copied = true;
                }
                a.y += 46.;
            }
        }
        a.y += 18.;
        a.note("Connected events may be sent to Claude for analysis. Reads and actions start with Ask permission.");
        a.y += 24.;
        let ready = !busy
            && !c.name.trim().is_empty()
            && !c.address.trim().is_empty()
            && (w.mode != BridgeMode::Url || self.copied && !self.secret.is_empty());
        if a.action("Register bridge", "", primary(ready)) {
            c.name = c.name.trim().into();
            c.address = c.address.trim().into();
            return Some(Command::Connect {
                connection: Box::new(c.clone()),
                secret: self.secret.to_string(),
            });
        }
        a.y += 50.;
        None
    }

    pub(super) fn settings(&mut self, a: &mut Page, c: &Connection) -> Option<Command> {
        let w = c.wire.as_ref()?;
        a.note(&format!("Bridge ID  ·  {}", c.credential));
        a.y += 10.;
        a.note(&c.status);
        a.y += 18.;
        if !w.online || !c.enabled {
            return None;
        }
        let h = w.hello.as_ref()?;
        let Some(schema) = &h.settings_schema else {
            a.note("This bridge has no configurable settings.");
            return None;
        };
        let Some(settings) = &w.settings else {
            a.note("Waiting for settings…");
            return None;
        };
        let model = SettingsSchema::read(schema);
        let SettingKind::Object { properties } = model.root.kind else {
            a.note("Unsupported root settings schema.");
            return None;
        };
        if model_requires_hidden_secret(schema) {
            a.note("This configuration contains nested secrets. Configure the bridge directly.");
            return None;
        }
        if self.base.as_ref() != Some(&settings.revision) {
            self.base = Some(settings.revision.clone());
            self.values.clear();
            self.secrets.clear();
        }
        let mut put = SettingsPut {
            base_revision: settings.revision.clone(),
            values: settings.values.clone(),
            secrets: Default::default(),
        };
        let mut invalid = false;
        for prop in properties {
            let Ok(key) = prop.name.parse::<armageddon_proto::Name>() else {
                continue;
            };
            let node = prop.node;
            let mut title = node.title.unwrap_or_else(|| prop.name.clone());
            if let Some(unit) = node.unit {
                title.push_str(&format!("  ·  {unit}"));
            }
            if prop.required {
                title.push_str(" *")
            }
            if node.read_only {
                a.note(&format!(
                    "{title}  ·  {}",
                    settings.values.get(&key).unwrap_or(&Value::Null)
                ));
                a.y += 15.;
                continue;
            }
            let value = settings.values.get(&key).or(node.default.as_ref());
            if matches!(&node.kind,SettingKind::String(s) if s.format==StringFormat::Secret) {
                put.values.remove(&key);
                let secret = self.secrets.entry(prop.name.clone()).or_default();
                label(a.ui.painter(), a.x, a.y + 10., &title, 15., "M", a.t.text);
                let r = rect(a.x, a.y + 31., a.w, 46.);
                a.ui.painter()
                    .rect(r, 9, a.t.bg, (1., a.t.line), StrokeKind::Inside);
                let mut inner = a.ui.new_child(
                    UiBuilder::new()
                        .max_rect(r.shrink(12.))
                        .id_salt(("v1-secret", &prop.name)),
                );
                inner.set_clip_rect(a.ui.clip_rect().intersect(r));
                let stored = settings.secrets_set.contains(&key);
                let mut field = TextEdit::singleline(&mut **secret)
                    .password(true)
                    .margin(0)
                    .frame(Frame::NONE)
                    .font(font(16., "R"))
                    .text_color(a.t.text)
                    .desired_width(a.w - 24.)
                    .hint_text(if stored {
                        "Leave blank to keep the saved value"
                    } else {
                        "Enter secret"
                    })
                    .show(&mut inner);
                field.state.clear_undoer();
                a.y += 99.;
                if !secret.is_empty() {
                    put.secrets
                        .insert(key, Some(armageddon_proto::Secret::new(secret.to_string())));
                } else if prop.required && !stored {
                    invalid = true;
                }
            } else {
                let list = matches!(node.kind, SettingKind::StringList(_));
                let text = matches!(node.kind, SettingKind::String(_));
                let field = self
                    .values
                    .entry(prop.name.clone())
                    .or_insert_with(|| match value {
                        Some(Value::String(v)) if text => v.clone(),
                        Some(Value::Array(items)) if list => items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Some(v) => v.to_string(),
                        None => String::new(),
                    });
                if matches!(node.kind, SettingKind::Boolean) {
                    label(a.ui.painter(), a.x, a.y + 19., &title, 15., "M", a.t.text);
                    if let Some(on) = a.t.segments(
                        a.ui,
                        &prop.name,
                        a.end(),
                        a.y,
                        field == "true",
                        [(false, "Off", 62.), (true, "On", 62.)].into_iter(),
                    ) {
                        *field = on.to_string()
                    }
                    a.y += 50.;
                } else {
                    if list {
                        title.push_str("  ·  One per line")
                    }
                    if let SettingKind::String(ref s) = node.kind
                        && !s.choices.is_empty()
                    {
                        title.push_str(&format!(
                            "  ·  {}",
                            s.choices
                                .iter()
                                .map(|c| c.value.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    }
                    let multi = list
                        || matches!(node.kind, SettingKind::Raw(_) | SettingKind::Object { .. });
                    if multi && !list {
                        title.push_str("  ·  JSON")
                    }
                    let hint = node
                        .examples
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    a.field(&title, field, hint, if multi { 84. } else { 46. });
                }
                if field.is_empty() && !list {
                    put.values.remove(&key);
                    invalid |= prop.required;
                } else if list {
                    put.values.insert(
                        key,
                        Value::Array(
                            field
                                .lines()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| Value::from(s.to_owned()))
                                .collect(),
                        ),
                    );
                } else if text {
                    put.values.insert(key, Value::String(field.clone()));
                } else if let Ok(v) = serde_json::from_str(field) {
                    put.values.insert(key, v);
                } else {
                    a.note("Enter a valid JSON value.");
                    a.y += 12.;
                    invalid = true;
                }
            }
            if let Some(help) = node.description {
                a.note(&help);
                a.y += 15.;
            }
        }
        a.note("Saving resets permissions and invalidates pending approvals for this bridge.");
        a.y += 18.;
        let save = a.action("Save settings", "", primary(!invalid));
        a.y += 54.;
        if save {
            self.secrets.clear();
            return Some(Command::BridgeSettings(c.id, c.revision, Box::new(put)));
        }
        None
    }
}

fn model_requires_hidden_secret(schema: &Value) -> bool {
    !SettingsSchema::hidden_secrets(schema).is_empty()
        || SettingsSchema::read(schema)
            .secret_places()
            .iter()
            .any(|path| path.len() != 1)
}
