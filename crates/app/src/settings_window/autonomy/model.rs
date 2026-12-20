//! Rows are addressed by the daemon's IDs. A label is never a lookup key.
use super::*;
use armageddon_proto::{
    ActionKind, BridgeId, RequestKind, StandardActionKind, StandardRequestKind,
    local_api::BridgeStatus,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub bridge: BridgeId,
    pub kind: ActionKind,
}

impl Target {
    pub fn base(row: &KindLevel) -> Self {
        Self {
            bridge: row.bridge.clone(),
            kind: row.kind.clone(),
        }
    }
    pub fn set(self, level: Level) -> AutonomyChange {
        AutonomyChange::Set {
            bridge: self.bridge,
            kind: self.kind,
            scope: None,
            level,
            confirmed: level == Level::Auto,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RequestTarget {
    pub bridge: BridgeId,
    pub kind: RequestKind,
}

impl RequestTarget {
    pub fn of(row: &RequestKindLevel) -> Self {
        Self {
            bridge: row.bridge.clone(),
            kind: row.kind.clone(),
        }
    }
    pub fn set(self, level: RequestLevel) -> AutonomyChange {
        AutonomyChange::SetRequest {
            bridge: self.bridge,
            kind: self.kind,
            level,
        }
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
        Level::Auto => "Always allow".into(),
        Level::Countdown { seconds } => format!("Countdown {seconds} s"),
        Level::Ask => "Ask".into(),
        Level::Never => "Never".into(),
    }
}

pub(super) fn request_level_name(level: RequestLevel) -> &'static str {
    match level {
        RequestLevel::Auto => "Always allow",
        RequestLevel::Ask => "Ask",
        RequestLevel::Never => "Never",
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

fn standard_request_label(kind: &RequestKind) -> Option<&'static str> {
    match kind.standard()? {
        StandardRequestKind::Search => Some("Search"),
        StandardRequestKind::Thread => Some("Read a thread"),
        StandardRequestKind::Object => Some("Read an item"),
        StandardRequestKind::ChangeDiff => Some("Read a change"),
        StandardRequestKind::Scan | StandardRequestKind::TestPing => None,
    }
}

pub(super) struct Snapshot {
    pub rules: Autonomy,
    pub bridges: Vec<Bridge>,
}

impl Snapshot {
    fn bridge_by_id(&self, id: &BridgeId) -> Option<&Bridge> {
        self.bridges
            .iter()
            .find(|b| &b.id == id && !matches!(b.status, BridgeStatus::Removing { .. }))
    }

    pub fn bridge(&self, t: &Target) -> Option<&Bridge> {
        self.bridge_by_id(&t.bridge)
    }

    pub fn request_bridge(&self, t: &RequestTarget) -> Option<&Bridge> {
        self.bridge_by_id(&t.bridge)
    }

    fn kind(&self, t: &Target) -> Option<&KindLevel> {
        self.rules
            .kinds
            .iter()
            .find(|r| r.bridge == t.bridge && r.kind == t.kind)
    }

    fn request_row(&self, t: &RequestTarget) -> Option<&RequestKindLevel> {
        self.rules
            .requests
            .iter()
            .find(|r| r.bridge == t.bridge && r.kind == t.kind)
    }

    fn levels(&self, t: &Target) -> Option<(Level, Option<Level>)> {
        self.kind(t).map(|r| (r.level, r.previous_level))
    }

    pub fn level(&self, t: &Target) -> Option<Level> {
        self.levels(t).map(|(level, _)| level)
    }

    pub fn previous(&self, t: &Target) -> Option<Level> {
        self.levels(t).and_then(|(_, previous)| previous)
    }

    pub fn request_level(&self, t: &RequestTarget) -> Option<RequestLevel> {
        self.request_row(t).map(|r| r.level)
    }

    pub fn can_apply(&self, t: &Target, level: Level) -> bool {
        // Keeping a capped level is itself a decision, once per affected rule.
        self.declared(t)
            && t.kind.local().is_none_or(|k| k.allows(level))
            && self.levels(t) != Some((level, None))
    }

    pub fn can_apply_request(&self, t: &RequestTarget, level: RequestLevel) -> bool {
        self.request_declared(t) && self.request_level(t) != Some(level)
    }

    pub fn declared(&self, t: &Target) -> bool {
        // The daemon's own kinds (git.push) are no bridge's to declare: the daemon lists one for
        // a bridge it serves, and it stands while that bridge does.
        if t.kind.local().is_some() {
            return self.bridge(t).is_some() && self.kind(t).is_some();
        }
        let Some(h) = self.bridge(t).and_then(|b| b.hello.as_ref()) else {
            return false;
        };
        self.kind(t).is_some()
            && h.action_kinds.iter().any(|k| k.kind == t.kind)
            && t.kind.standard() != Some(StandardActionKind::TestEcho)
    }

    pub fn request_declared(&self, t: &RequestTarget) -> bool {
        let Some(h) = self.request_bridge(t).and_then(|b| b.hello.as_ref()) else {
            return false;
        };
        self.request_row(t).is_some()
            && h.request_kinds.iter().any(|k| k.kind == t.kind)
            && !matches!(
                t.kind.standard(),
                Some(StandardRequestKind::TestPing | StandardRequestKind::Scan)
            )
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
        let mut identity = format!("{bridge_name} ({}) · {label} ({})", t.bridge, t.kind);
        if let Some(user) = &account {
            identity.push_str(&format!(" · as {user}"));
        }
        let title = label;
        let duplicate = self
            .bridges
            .iter()
            .any(|b| b.id != t.bridge && visible(&b.name) == bridge_name)
            || hello.is_some_and(|h| {
                h.action_kinds
                    .iter()
                    .any(|k| k.kind != t.kind && visible(&k.label) == title)
            });
        let subtitle = if duplicate || !self.declared(t) {
            format!("{bridge_name} · {} · {}", t.bridge, t.kind)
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

    pub fn request_names(&self, t: &RequestTarget) -> Names {
        let bridge = self.request_bridge(t);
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
        let label = hello
            .and_then(|h| h.request_kinds.iter().find(|k| k.kind == t.kind))
            .and_then(|k| k.label.as_deref())
            .map(visible)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| standard_request_label(&t.kind).map(str::to_owned))
            .unwrap_or_else(|| t.kind.to_string());
        let mut identity = format!("{bridge_name} ({}) · {label} ({})", t.bridge, t.kind);
        if let Some(user) = &account {
            identity.push_str(&format!(" · as {user}"));
        }
        let title = label;
        let duplicate = self
            .bridges
            .iter()
            .any(|b| b.id != t.bridge && visible(&b.name) == bridge_name)
            || hello.is_some_and(|h| {
                h.request_kinds.iter().any(|k| {
                    k.kind != t.kind
                        && k.label
                            .as_deref()
                            .map(visible)
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| standard_request_label(&k.kind).map(str::to_owned))
                            .unwrap_or_else(|| k.kind.to_string())
                            == title
                })
            });
        let subtitle = if duplicate || !self.request_declared(t) {
            format!("{bridge_name} · {} · {}", t.bridge, t.kind)
        } else {
            bridge_name
        };
        Names {
            title,
            subtitle,
            identity,
            warning: String::new(),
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
        AutonomyChange::SetRequest {
            bridge,
            kind,
            level,
        } => reply
            .requests
            .iter()
            .any(|r| &r.bridge == bridge && &r.kind == kind && r.level == *level),
    }
}
