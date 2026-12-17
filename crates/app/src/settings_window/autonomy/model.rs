//! Rows are addressed by the daemon's IDs. A label is never a lookup key.
use super::*;
use armageddon_proto::{
    ActionKind, BridgeId, ScopeId, StandardActionKind, local_api::BridgeStatus,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub scope: Option<ScopeId>,
}

impl Target {
    pub fn base(row: &KindLevel) -> Self {
        Self {
            bridge: row.bridge.clone(),
            kind: row.kind.clone(),
            scope: None,
        }
    }
    pub fn scoped(row: &Override) -> Self {
        Self {
            bridge: row.bridge.clone(),
            kind: row.kind.clone(),
            scope: Some(row.scope.clone()),
        }
    }
    pub fn supports_scopes(&self) -> bool {
        !matches!(
            self.kind.standard(),
            None | Some(StandardActionKind::TestEcho)
        )
    }
    pub fn set(self, level: Level) -> AutonomyChange {
        AutonomyChange::Set {
            bridge: self.bridge,
            kind: self.kind,
            scope: self.scope,
            level,
            confirmed: level == Level::Auto,
        }
    }
    pub fn remove(self, rules: &Autonomy) -> Option<AutonomyChange> {
        let scope = self.scope?;
        let confirmed = rules.removal_may_enable_auto(&self.bridge, &self.kind, &scope);
        Some(AutonomyChange::Remove {
            bridge: self.bridge,
            kind: self.kind,
            scope,
            confirmed,
        })
    }
}

// Ignore coverage, heartbeats and health messages. These can change during
// an edit without changing the identity or the declarations it refers to.
pub(super) fn same_bridges(left: &[Bridge], right: &[Bridge]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    // Subscription pushes append rows. A fresh list can be in a different
    // order after a tied timestamp or a clock change. Consume each ID once.
    let mut rows: std::collections::HashMap<_, _> = left.iter().map(|b| (&b.id, b)).collect();
    rows.len() == left.len()
        && right.iter().all(|b| {
            let Some(a) = rows.remove(&b.id) else {
                return false;
            };
            a.enabled == b.enabled
                && a.name == b.name
                && a.registered_at == b.registered_at
                && a.mode == b.mode
                && a.hello == b.hello
                && matches!(a.status, BridgeStatus::Removing { .. })
                    == matches!(b.status, BridgeStatus::Removing { .. })
        })
}

pub(super) fn visible(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if armageddon_proto::text::is_escaped(c) {
            out.extend(c.escape_unicode());
        } else {
            if c == '\\' {
                out.push(c);
            }
            out.push(c);
        }
    }
    out
}

pub(super) fn level_name(level: Level) -> String {
    match level {
        Level::Ask => "Ask".into(),
        Level::Never => "Never".into(),
        Level::Countdown { seconds } => format!("Countdown {seconds} s"),
        Level::Auto => "Auto".into(),
    }
}

pub(super) fn seconds(raw: &str) -> Option<u32> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse()
        .ok()
        .filter(|v| (1..=MAX_COUNTDOWN_SECONDS).contains(v))
}

pub(super) struct Snapshot {
    pub rules: Autonomy,
    pub bridges: Vec<Bridge>,
}

impl Snapshot {
    pub fn bridge(&self, t: &Target) -> Option<&Bridge> {
        self.bridges
            .iter()
            .find(|b| b.id == t.bridge && !matches!(b.status, BridgeStatus::Removing { .. }))
    }

    fn kind(&self, t: &Target) -> Option<&KindLevel> {
        self.rules
            .kinds
            .iter()
            .find(|r| r.bridge == t.bridge && r.kind == t.kind)
    }

    pub fn base(&self, t: &Target) -> Option<Level> {
        self.kind(t).map(|r| r.level)
    }

    fn levels(&self, t: &Target) -> Option<(Level, Option<Level>)> {
        match &t.scope {
            None => self.kind(t).map(|r| (r.level, r.previous_level)),
            Some(id) => self
                .rules
                .overrides
                .iter()
                .find(|r| r.bridge == t.bridge && r.kind == t.kind && &r.scope == id)
                .map(|r| (r.level, r.previous_level)),
        }
    }

    pub fn level(&self, t: &Target) -> Option<Level> {
        self.levels(t).map(|(level, _)| level)
    }

    pub fn previous(&self, t: &Target) -> Option<Level> {
        self.levels(t).and_then(|(_, previous)| previous)
    }

    pub fn can_apply(&self, t: &Target, level: Level) -> bool {
        // Keeping a capped level is itself a decision, once per affected rule.
        self.declared(t)
            && t.kind.local().is_none_or(|k| k.allows(level))
            && self.levels(t) != Some((level, None))
    }

    // Removing an expired scope still requires the current kind and its base level.
    pub fn listing(&self, t: &Target) -> Option<&armageddon_proto::local_api::bridges::HelloFacts> {
        let h = self.bridge(t)?.hello.as_ref()?;
        (self.kind(t).is_some()
            && h.action_kinds.iter().any(|k| k.kind == t.kind)
            && t.kind.standard() != Some(StandardActionKind::TestEcho))
        .then_some(h)
    }

    pub fn declared(&self, t: &Target) -> bool {
        // The daemon's own kinds (git.push) are no bridge's to declare: the daemon lists one for
        // a bridge it serves, and it stands while that bridge does. They have no scopes.
        if t.kind.local().is_some() {
            return t.scope.is_none() && self.bridge(t).is_some() && self.kind(t).is_some();
        }
        self.listing(t).is_some_and(|h| {
            t.scope
                .as_ref()
                .is_none_or(|id| t.supports_scopes() && h.scopes.iter().any(|s| &s.id == id))
        })
    }

    pub fn unused<'a>(&'a self, t: &'a Target) -> impl Iterator<Item = Target> + 'a {
        self.listing(t)
            .into_iter()
            .filter(|_| t.scope.is_none() && t.supports_scopes())
            .flat_map(|h| &h.scopes)
            .map(|s| Target {
                scope: Some(s.id.clone()),
                ..t.clone()
            })
            .filter(|row| self.level(row).is_none())
    }

    pub fn names(&self, t: &Target) -> Names {
        let bridge = self.bridge(t);
        let hello = bridge.and_then(|b| b.hello.as_ref());
        let account = hello.and_then(|h| h.account.as_ref());
        let who = account
            .and_then(|a| a.name.as_deref())
            .filter(|n| !n.trim().is_empty())
            .map(|n| format!("@{}", visible(n.trim_start_matches('@'))));
        let account = account.map(|a| {
            let id = visible(a.id.as_str());
            who.as_ref()
                .map_or_else(|| id.clone(), |n| format!("{n} ({id})"))
        });
        let bridge_name = bridge
            .map(|b| visible(&b.name))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| t.bridge.to_string());
        let local = t.kind.local().map(|k| match k {
            armageddon_proto::vocab::LocalActionKind::GitPush => "Push a fix".to_owned(),
        });
        let label = local
            .or_else(|| {
                hello
                    .and_then(|h| h.action_kinds.iter().find(|k| k.kind == t.kind))
                    .map(|k| visible(&k.label))
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| t.kind.to_string());
        let scope = t.scope.as_ref().map(|id| {
            hello
                .and_then(|h| h.scopes.iter().find(|s| &s.id == id))
                .map(|s| visible(&s.label))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| id.to_string())
        });
        let mut identity = format!("{bridge_name} ({}) · {label} ({})", t.bridge, t.kind);
        if let (Some(name), Some(id)) = (&scope, &t.scope) {
            identity.push_str(&format!(" · {name} ({id})"));
        }
        if let Some(user) = &account {
            identity.push_str(&format!(" · as {user}"));
        }
        let duplicate_scope = hello.is_some_and(|h| {
            h.scopes.iter().any(|s| {
                Some(&s.id) != t.scope.as_ref() && Some(&visible(&s.label)) == scope.as_ref()
            })
        });
        let title = match scope {
            Some(name) if t.kind.as_str() == "message.reply" => format!("Reply in {name}"),
            Some(name) => format!("{label} · {name}"),
            None => label,
        };
        let duplicate = self
            .bridges
            .iter()
            .any(|b| b.id != t.bridge && visible(&b.name) == bridge_name)
            || hello.is_some_and(|h| {
                h.action_kinds
                    .iter()
                    .any(|k| k.kind != t.kind && visible(&k.label) == title)
            });
        let subtitle = if duplicate || duplicate_scope || !self.declared(t) {
            let mut s = format!("{bridge_name} · {} · {}", t.bridge, t.kind);
            if let Some(id) = &t.scope {
                s.push_str(&format!(" · {id}"));
            }
            s
        } else {
            bridge_name.clone()
        };
        let warning = format!(
            "Acts on {subtitle}{} without asking",
            who.map(|u| format!(" as {u}")).unwrap_or_default()
        );
        Names {
            title,
            subtitle,
            identity,
            warning,
        }
    }
}

pub(super) struct Names {
    pub title: String,
    pub subtitle: String,
    pub identity: String,
    pub warning: String,
}

pub(super) fn applied(reply: &AppliedAutonomy, change: &AutonomyChange) -> bool {
    match change {
        AutonomyChange::Set {
            bridge,
            kind,
            scope: None,
            level,
            ..
        } => reply.kinds.iter().any(|r| {
            &r.bridge == bridge
                && &r.kind == kind
                && r.level == *level
                && r.previous_level.is_none()
        }),
        AutonomyChange::Set {
            bridge,
            kind,
            scope: Some(id),
            level,
            ..
        } => reply.overrides.iter().any(|r| {
            &r.bridge == bridge
                && &r.kind == kind
                && &r.scope == id
                && r.level == *level
                && r.previous_level.is_none()
        }),
        AutonomyChange::Remove {
            bridge,
            kind,
            scope,
            ..
        } => !reply
            .overrides
            .iter()
            .any(|r| &r.bridge == bridge && &r.kind == kind && &r.scope == scope),
    }
}
