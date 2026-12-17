//! One saved Splunk investigation per bridge. Both calls require Decide.
//! Only an incoming watched alert on the bound registration with both the
//! exact subject and the exact scope may trigger the saved query. No alert
//! text supplies syntax or recipients. A Slack message is still a proposal.
//!
//! The writer compares a fresh snapshot in its transaction, including private
//! registration identities. Recheck those bindings and the Investigator ask
//! policy before use. Never log the query or substitute a masked or cut value.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::asks::MAX_CALL_CHARS;
use crate::error::Problem;
use crate::ids::ascii_grammar;
use crate::limits::MAX_SCOPES;
use crate::local_api::IncidentMappingId;
use crate::macros::checked_string;
use crate::text::{Bounded, is_escaped};
use crate::{BridgeId, OpaqueId, Ref, ScopeId, jcs};

/// Fix a half-open interval of observed data at preparation, ending by
/// dispatch and containing the trigger. These are policy, never input fields.
pub const MAX_WINDOW_SECONDS: u32 = 1_800;
pub const SAMPLE_SECONDS: u32 = 60;
pub const SEARCH_LIMIT: u32 = 50;
pub const MAX_QUERY_BYTES: usize = 4096;
pub const MAX_CHANNELS: usize = 1024;

checked_string! {
    /// Opaque and specific to this bridge. Invalidate on any registration
    /// change (including remove/re-add), choices, saved mapping or ask policy
    /// change. Never expose registration secrets or reuse a previous revision.
    pub struct IncidentRevision;
    check = |value| {
        fn allowed(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') }
        ascii_grammar(value, "incident revision", allowed, allowed, 128)
    };
    schema = {"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"};
}

// Reject invisible characters, bridge tokens and the redaction marker.
// The daemon must also check against its actual secrets before saving or
// returning data and on the final permission call and explanation at use.
fn displayable(s: &str) -> bool {
    !s.trim().is_empty()
        && !s.chars().any(is_escaped)
        && !s.match_indices("armb_").any(|(at, prefix)| {
            let tail = s.get(at + prefix.len()..).unwrap_or_default();
            tail.starts_with("[redacted]")
                || tail.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
}

/// Literal UTF-8, including leading and trailing spaces. Never interpolate.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct IncidentQuery(String);

impl IncidentQuery {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IncidentQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IncidentQuery(…)")
    }
}

impl TryFrom<String> for IncidentQuery {
    type Error = &'static str;

    fn try_from(query: String) -> Result<Self, Self::Error> {
        if query.len() > MAX_QUERY_BYTES || !displayable(&query) {
            return Err("expected a complete, displayable search of at most 4096 bytes");
        }
        Ok(Self(query))
    }
}

/// A label accepted by the incident draft and chart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct IncidentMetric(String);

impl IncidentMetric {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for IncidentMetric {
    type Error = &'static str;

    fn try_from(metric: String) -> Result<Self, Self::Error> {
        if metric.len() > 48
            || !metric.starts_with(|c: char| c.is_ascii_alphabetic())
            || metric.ends_with(' ')
            || !metric
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
            || !displayable(&metric)
        {
            return Err("expected a displayable metric label of at most 48 ASCII characters");
        }
        Ok(Self(metric))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IncidentUnit {
    #[serde(rename = "ms")]
    Milliseconds,
    #[serde(rename = "%")]
    Percent,
}

impl IncidentUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Milliseconds => "ms",
            Self::Percent => "%",
        }
    }
}

// An explicit null must never drop a destination or turn a replace into a create.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetIncidentSettings {
    pub bridge: BridgeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentSettings {
    pub bridge: BridgeId,
    pub revision: IncidentRevision,
    /// From Investigator settings. This API cannot change the permission policy.
    pub ask: bool,
    pub source: IncidentSourceState,
    /// Exact watched source scopes in ID order.
    pub scopes: Bounded<ScopeId, MAX_SCOPES>,
    /// Complete eligible destinations in (bridge, scope) order. Never a prefix.
    pub channels: Bounded<IncidentChannel, MAX_CHANNELS>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub saved: Option<IncidentMapping>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentSourceState {
    Ready,
    Disabled,
    Unavailable,
    Unsupported,
    /// Withhold all channel choices. As for other non-ready states, only
    /// removing the exact saved mapping is available.
    TooManyDestinations,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentMapping {
    pub id: IncidentMappingId,
    pub config: IncidentConfig,
    /// Keep the original selection visible when it can no longer run.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub problem: Option<IncidentProblem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentProblem {
    SourceUnavailable,
    MissingScope,
    DestinationUnavailable,
    MissingChannel,
    RegistrationChanged,
    SenderChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentConfig {
    /// An independent literal `splunk:search:<app>/<name>` ref. Never derive it from scope.
    pub subject: Ref,
    pub scope: ScopeId,
    pub query: IncidentQuery,
    pub metric: IncidentMetric,
    pub unit: IncidentUnit,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<IncidentChannel>,
}

/// An exact watched Slack channel and the account that would send there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentChannel {
    pub bridge: BridgeId,
    pub account: OpaqueId,
    pub scope: ScopeId,
    pub to: Ref,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyIncidentSettings {
    pub bridge: BridgeId,
    pub revision: IncidentRevision,
    pub change: IncidentChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IncidentChange {
    /// Without replace, refuse to overwrite any mapping. Each Set issues a
    /// new ID even if the same configuration was explicitly chosen again.
    Set {
        config: IncidentConfig,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        replace: Option<IncidentMappingId>,
    },
    Remove {
        id: IncidentMappingId,
    },
}

fn invalid(path: impl Into<String>, message: &str) -> Result<(), Vec<Problem>> {
    Err(vec![Problem::new(path, message)])
}

impl GetIncidentSettings {
    pub fn check_result(&self, settings: &IncidentSettings) -> Result<(), Vec<Problem>> {
        if self.bridge != settings.bridge {
            return invalid("bridge", "expected the requested bridge");
        }
        settings.check()
    }
}

impl IncidentChannel {
    fn valid_for(&self, source: &BridgeId) -> bool {
        let id = self.to.key();
        self.bridge != *source
            && displayable(self.account.as_str())
            && self.to.system() == "slack"
            && self.to.ref_type() == "channel"
            && id.starts_with(['C', 'G'])
            && id.len() >= 2
            && id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && self.scope.as_str().strip_prefix("channel:") == Some(id)
    }
}

impl IncidentConfig {
    fn check(&self, bridge: &BridgeId, path: &str) -> Result<(), Vec<Problem>> {
        if self.subject.system() != "splunk"
            || self.subject.ref_type() != "search"
            || !self
                .subject
                .key()
                .split_once('/')
                .is_some_and(|(app, name)| {
                    !app.is_empty() && !name.is_empty() && !name.contains('/')
                })
            || !displayable(self.subject.as_str())
        {
            return invalid(format!("{path}.subject"), "expected a Splunk search ref");
        }
        if !displayable(self.scope.as_str()) {
            return invalid(format!("{path}.scope"), "expected a displayable scope");
        }
        if self.channel.as_ref().is_some_and(|c| !c.valid_for(bridge)) {
            return invalid(
                format!("{path}.channel"),
                "expected a Slack account and matching channel",
            );
        }
        // The permission dialog shows the entire canonical call, including
        // JSON escaping. Never shorten the query to fit.
        let params =
            serde_json::json!({"query":self.query, "scope":self.scope, "limit":SEARCH_LIMIT});
        if !jcs::to_string(&params)
            .is_ok_and(|s| s.chars().count() <= MAX_CALL_CHARS && displayable(&s))
        {
            return invalid(
                format!("{path}.query"),
                "the whole search must fit the permission dialog",
            );
        }
        Ok(())
    }
}

impl ApplyIncidentSettings {
    /// Structural checks only. Recheck against current choices in the writer.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        match &self.change {
            IncidentChange::Set { config, .. } => config.check(&self.bridge, "change.config"),
            IncidentChange::Remove { .. } => Ok(()),
        }
    }

    /// A successful write returns the full updated snapshot. An inconsistent
    /// reply requires a fresh read. Never replay the change.
    pub fn check_result(&self, after: &IncidentSettings) -> Result<(), Vec<Problem>> {
        self.check()?;
        after.check()?;
        if after.bridge != self.bridge || after.revision == self.revision {
            return invalid("revision", "expected an updated snapshot for this bridge");
        }
        match (&self.change, &after.saved) {
            (IncidentChange::Remove { .. }, None) => Ok(()),
            (IncidentChange::Set { config, replace }, Some(saved))
                if after.source == IncidentSourceState::Ready
                    && saved.problem.is_none()
                    && &saved.config == config
                    && Some(&saved.id) != replace.as_ref() =>
            {
                Ok(())
            }
            _ => invalid("saved", "unexpected saved investigation"),
        }
    }
}

impl IncidentSettings {
    /// Validate the complete reply before using it. On a read, also compare
    /// the bridge with the requested ID.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        if self.scopes.windows(2).any(|p| p[0] >= p[1])
            || self.scopes.iter().any(|s| !displayable(s.as_str()))
        {
            return invalid("scopes", "expected distinct displayable scopes in order");
        }
        if self.source == IncidentSourceState::TooManyDestinations && !self.channels.is_empty() {
            return invalid("channels", "cannot show a partial list of destinations");
        }
        for group in self.channels.chunk_by(|a, b| a.bridge == b.bridge) {
            if group.len() > MAX_SCOPES
                || group
                    .iter()
                    .any(|c| c.account != group[0].account || !c.valid_for(&self.bridge))
            {
                return invalid(
                    "channels",
                    "expected one sender and matching Slack channels per bridge",
                );
            }
        }
        if self
            .channels
            .windows(2)
            .any(|p| (&p[0].bridge, &p[0].scope) >= (&p[1].bridge, &p[1].scope))
        {
            return invalid("channels", "expected distinct channels in order");
        }
        if let Some(saved) = &self.saved {
            saved.config.check(&self.bridge, "saved.config")?;
            let missing_scope = !self.scopes.contains(&saved.config.scope);
            let missing_channel = saved
                .config
                .channel
                .as_ref()
                .is_some_and(|c| !self.channels.contains(c));
            let ready = self.source == IncidentSourceState::Ready;
            let consistent = match saved.problem {
                None => !ready || (!missing_scope && !missing_channel),
                Some(IncidentProblem::SourceUnavailable) => !ready,
                Some(IncidentProblem::MissingScope) => missing_scope,
                Some(
                    IncidentProblem::DestinationUnavailable
                    | IncidentProblem::MissingChannel
                    | IncidentProblem::SenderChanged,
                ) => missing_channel,
                // Re-registration can leave every public field unchanged.
                Some(IncidentProblem::RegistrationChanged) => true,
            };
            if !consistent {
                return invalid("saved.problem", "inconsistent saved investigation");
            }
        }
        Ok(())
    }

    /// Compare with the entire current snapshot, including sender identity.
    /// The revision comparison must cover private registration changes too.
    pub fn check_change(&self, apply: &ApplyIncidentSettings) -> Result<(), Vec<Problem>> {
        self.check()?;
        apply.check()?;
        if self.bridge != apply.bridge || self.revision != apply.revision {
            return invalid("revision", "refresh this bridge before changing settings");
        }
        let current = self.saved.as_ref().map(|m| &m.id);
        match &apply.change {
            IncidentChange::Set { config, replace } => {
                if replace.as_ref() != current {
                    return invalid("change.replace", "the saved investigation changed");
                }
                if self.source != IncidentSourceState::Ready || !self.scopes.contains(&config.scope)
                {
                    return invalid("change.config.scope", "select an available watched scope");
                }
                if config
                    .channel
                    .as_ref()
                    .is_some_and(|c| !self.channels.contains(c))
                {
                    return invalid(
                        "change.config.channel",
                        "select an available channel and sender",
                    );
                }
            }
            IncidentChange::Remove { id } if current != Some(id) => {
                return invalid("change.id", "the saved investigation changed");
            }
            IncidentChange::Remove { .. } => {}
        }
        Ok(())
    }
}
