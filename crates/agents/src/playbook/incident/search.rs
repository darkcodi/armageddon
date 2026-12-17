//! One saved Splunk read. The writer owns fresh ids, an active watched
//! registration, current settings, and the single-use reservation. Nothing
//! here executes a request or recovers an uncertain attempt.

use armageddon_proto::{
    RequestCall, StandardRequestKind, Timestamp, jcs,
    local_api::{
        agents::{
            asks::{
                Answer, AskRow, AskState, AskWhat, Call, Cut, MAX_CALL_CHARS, MAX_SHORT_CHARS,
                MAX_WHY_CHARS, Permission, PermissionChoice,
            },
            settings::{AgentSettings, RoleSettings},
        },
        ids::{AskId, WorkstreamId},
        proposals::AgentRole,
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    CheckedSearch, ConfiguredRoute, Destination, DraftError, IncidentDraft, MAX_HITS,
    MAX_QUERY_BYTES, MAX_WINDOW_NS, Report, SECOND_NS, SavedSearch, SavedSeries, State, Unit,
    clean, draft,
};
use crate::McpTool;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The saved investigation is unavailable or has changed.")]
    Unavailable,
    #[error("The saved search cannot be displayed in full.")]
    Display,
    #[error("The search was not allowed for this attempt.")]
    Permission,
    #[error("The search has expired.")]
    Expired,
    #[error("The first resolution did not match the reserved search.")]
    Resolution,
}

/// Rebuild with the writer's latest observations and settings at each step.
/// The sampling window and query are fixed before asking. No part of the
/// alert supplies search syntax, a unit, a metric or a destination.
#[derive(Clone, Copy)]
pub struct Plan<'a> {
    pub workstream: &'a WorkstreamId,
    pub settings: &'a AgentSettings,
    pub series: SavedSeries<'a>,
    pub route: Option<ConfiguredRoute<'a>>,
    pub deadline: Timestamp,
}

struct Facts {
    key: String,
    what: Option<AskWhat>,
    call: RequestCall,
}

/// Consumed even on refusal. Persist the private key with the original ask.
pub struct Prepared {
    key: String,
    what: Option<AskWhat>,
    ask: Option<AskId>,
    at: Timestamp,
}

/// The key and ended row read together from the store. A public AskRow
/// alone cannot prove the registration or which request was authorized.
pub struct Decision<'a> {
    pub key: &'a str,
    pub row: &'a AskRow,
}

/// Reserve exactly this call on this registration at started_at. The
/// writer must enforce uniqueness before dispatch, including on restart.
pub struct Authorized {
    key: String,
    source: SavedSearch,
    call: RequestCall,
    started_at: Timestamp,
}

pub struct Investigation<'a> {
    pub report: Report<'a>,
    /// None for no route. A failed draft still leaves the observations.
    pub draft: Option<Result<IncidentDraft, DraftError>>,
}

impl<'a> Plan<'a> {
    /// Supply a fresh ask id exactly when investigator_ask includes this
    /// bridge. No broad rule or remembered choice can answer this prompt.
    pub fn prepare(self, ask: Option<AskId>) -> Result<Prepared, Error> {
        let at = self.series.spec.trigger.as_of();
        self.prepare_at(ask, at)
    }

    /// After a restart: the same preparation as at `at`, the run's original time, which a
    /// permission asked then keeps as its asked_at. Never later than this snapshot.
    pub fn prepare_at(self, ask: Option<AskId>, at: Timestamp) -> Result<Prepared, Error> {
        if at > self.series.spec.trigger.as_of() {
            return Err(Error::Unavailable);
        }
        if at >= self.deadline {
            return Err(Error::Expired);
        }
        let facts = self.facts()?;
        if ask.is_some() != facts.what.is_some() {
            return Err(Error::Permission);
        }
        Ok(Prepared {
            key: facts.key,
            what: facts.what,
            ask,
            at,
        })
    }

    fn validate(self) -> Result<&'a RoleSettings, Error> {
        let series = self.series;
        let source = series.source;
        let spec = series.spec;
        let current = spec.trigger;
        let alert = current.alert();
        let mut roles = self
            .settings
            .roles
            .iter()
            .filter(|r| r.role == AgentRole::Investigator);
        let role = roles.next().ok_or(Error::Unavailable)?;
        let span = spec.window.to().as_jiff().as_nanosecond()
            - spec.window.from().as_jiff().as_nanosecond();
        if role.at_once == 0
            || roles.next().is_some()
            || self.settings.total.at_once == 0
            || current.state() != &State::Observed
            || current.bridge() != &source.bridge
            || current.registration() != &source.registration
            || current.subject() != &source.subject
            || current.scope() != &source.scope
            || self
                .route
                .is_some_and(|r| r.source != source || r.revision != series.revision)
            || spec.window.from() < current.from
            || spec.window.to() > current.as_of()
            || !spec.window.contains(alert.at)
            || span > MAX_WINDOW_NS
            || spec.span_seconds == 0
            || i128::from(spec.span_seconds) * SECOND_NS > span
            || !(1..=MAX_HITS as u32).contains(&spec.limit)
            || !matches!(
                (series.unit, spec.unit),
                (Unit::Milliseconds, "ms") | (Unit::Percent, "%")
            )
        {
            return Err(Error::Unavailable);
        }
        let mask = current.mask;
        if spec.query.len() > MAX_QUERY_BYTES
            || spec.metric.len() > 48
            || !clean(spec.query, mask)
            || spec.query.contains("armb_[redacted]")
            || !clean(spec.unit, mask)
            || !clean(spec.metric, mask)
        {
            return Err(Error::Display);
        }
        Ok(role)
    }

    fn facts(self) -> Result<Facts, Error> {
        let role = self.validate()?;
        let series = self.series;
        let source = series.source;
        let spec = series.spec;
        let mask = spec.trigger.mask;
        let params = json!({"query":spec.query, "scope":source.scope, "limit":spec.limit});
        let line = jcs::to_string(&params).map_err(|_| Error::Display)?;
        let why = format!(
            "Check {} for {} ({}), every {} seconds from {} up to but excluding {}. Saved search revision {}.",
            source.subject,
            spec.metric,
            spec.unit,
            spec.span_seconds,
            spec.window.from(),
            spec.window.to(),
            series.revision,
        );
        if line.chars().count() > MAX_CALL_CHARS
            || why.chars().count() > MAX_WHY_CHARS
            || !clean(&line, mask)
            || !clean(&why, mask)
        {
            return Err(Error::Display);
        }
        let call = RequestCall {
            request_id: spec.request.clone(),
            kind: StandardRequestKind::Search.into(),
            params: params.as_object().ok_or(Error::Unavailable)?.clone(),
            deadline: self.deadline,
        };
        let ask = self.settings.investigator_ask.contains(&source.bridge);
        let what = ask.then(|| {
            AskWhat::Permission(Permission {
                tool: Cut::new(&McpTool::BridgeRequest.rule(), MAX_SHORT_CHARS),
                display_name: None,
                call: Call::Bridge {
                    bridge: source.bridge.clone(),
                    kind: call.kind.clone(),
                    params: line,
                    why: Cut::new(&why, MAX_WHY_CHARS),
                },
                always_allow: None,
            })
        });

        Ok(Facts {
            key: self.key(&call, role, ask)?,
            what,
            call,
        })
    }

    // A versioned tuple of typed fields, including identities which must
    // never be added to v1 params or the user-facing explanation. Time and
    // coverage can advance, but the original episode and plan cannot.
    fn key(self, call: &RequestCall, role: &RoleSettings, ask: bool) -> Result<String, Error> {
        let series = self.series;
        let source = series.source;
        let spec = series.spec;
        let alert = spec.trigger.alert();
        let route = self.route.map(|r| {
            let c = r.channel;
            (&c.bridge, c.registration, &c.account, &c.scope, &c.to)
        });
        let bytes = serde_json::to_vec(&(
            "incident-search-v1",
            self.workstream,
            spec.session,
            call,
            (self.settings.revision, role, ask),
            (
                &source.bridge,
                source.registration,
                &source.scope,
                &source.subject,
            ),
            (
                series.revision,
                spec.metric,
                spec.unit,
                spec.span_seconds,
                spec.window,
                route,
            ),
            (
                &alert.event,
                alert.revision,
                alert.revised_at,
                alert.at,
                alert.kind.as_str(),
                alert.severity,
                &alert.value,
                &alert.threshold,
                &alert.reported,
            ),
        ))
        .map_err(|_| Error::Unavailable)?;
        Ok(format!(
            "incident-{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
        ))
    }
}

impl Prepared {
    /// Store with the session's ask. Never infer this from displayed fields.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// When present, use the supplied ask id and the original incident's
    /// as_of as asked_at. The writer must store this without a rule.
    pub fn permission(&self) -> Option<&AskWhat> {
        self.what.as_ref()
    }

    /// Authorize against a fresh snapshot in the reservation transaction.
    pub fn authorize(
        self,
        current: Plan<'_>,
        decision: Option<Decision<'_>>,
    ) -> Result<Authorized, Error> {
        let now = current.series.spec.trigger.as_of();
        self.authorize_at(current, decision, now)
    }

    /// After a restart, inside the writer only: the authorization the persisted reservation
    /// made at `started_at`, rebuilt against a fresh snapshot. The writer must compare the
    /// result with that reservation before using it.
    pub fn reauthorize(
        self,
        current: Plan<'_>,
        decision: Option<Decision<'_>>,
        started_at: Timestamp,
    ) -> Result<Authorized, Error> {
        if started_at > current.series.spec.trigger.as_of() {
            return Err(Error::Unavailable);
        }
        self.authorize_at(current, decision, started_at)
    }

    fn authorize_at(
        self,
        current: Plan<'_>,
        decision: Option<Decision<'_>>,
        now: Timestamp,
    ) -> Result<Authorized, Error> {
        let facts = current.facts()?;
        let spec = current.series.spec;
        if facts.key != self.key || facts.what != self.what || now < self.at {
            return Err(Error::Unavailable);
        }
        if now >= current.deadline {
            return Err(Error::Expired);
        }
        match (self.ask, self.what, decision) {
            (None, None, None) => {}
            (Some(id), Some(what), Some(Decision { key, row }))
                if key == self.key
                    && row.id == id
                    && &row.session == spec.session
                    && row.role == AgentRole::Investigator
                    && row.workstream.as_ref().map(|w| &w.id) == Some(current.workstream)
                    && row.asked_at == self.at
                    && row.what == what
                    && !row.needs_you
                    && matches!(row.state, AskState::Answered {
                        answer: Answer::Permission(PermissionChoice::AllowOnce), at
                    } if at >= self.at && at <= now) => {}
            _ => return Err(Error::Permission),
        }
        Ok(Authorized {
            key: self.key,
            source: current.series.source.clone(),
            call: facts.call,
            started_at: now,
        })
    }
}

impl Authorized {
    pub fn source(&self) -> &SavedSearch {
        &self.source
    }
    pub fn call(&self) -> &RequestCall {
        &self.call
    }
    pub fn started_at(&self) -> Timestamp {
        self.started_at
    }

    /// Consume once, even for a failed, late or mismatched resolution. The
    /// writer supplies frozen membership from the first resolution only.
    pub fn settle<'a>(
        self,
        current: Plan<'a>,
        read: CheckedSearch<'_>,
        destination: Option<Destination<'_>>,
    ) -> Result<Investigation<'a>, Error> {
        if current.facts()?.key != self.key {
            return Err(Error::Unavailable);
        }
        if read.call != &self.call || read.started_at != self.started_at {
            return Err(Error::Resolution);
        }
        let series = current.series;
        let incident = series.spec.trigger;
        let report = incident
            .with_search(read, series.spec)
            .map_err(|_| Error::Resolution)?;
        let draft = current.route.map(|route| {
            draft(
                incident,
                read,
                series,
                route,
                destination.ok_or(DraftError::Destination)?,
            )
        });
        Ok(Investigation { report, draft })
    }
}
