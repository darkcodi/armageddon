//! One literal search and optionally one selected Slack sender per Splunk
//! registration. Settings never authorize a tool call or an action.
use super::proposals::{autonomy_revision, invalid_all, not_found};
use super::{CallError, Store, StoreError};
use armageddon_proto::local_api::agents::incident::{
    ApplyIncidentSettings, GetIncidentSettings, IncidentChange, IncidentChannel, IncidentConfig,
    IncidentMapping, IncidentProblem, IncidentRevision, IncidentSettings, IncidentSourceState,
    MAX_CHANNELS,
};
use armageddon_proto::local_api::bounds::{MAX_INBOX_BYTES, json_len};
use armageddon_proto::local_api::pins::PinsChange;
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::{Bounded, BridgeId, BridgeState, Hello};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const VERSION: &str = "SELECT i.generation,a.revision FROM incident_epoch i JOIN agent_settings a
 WHERE i.singleton=1 AND a.singleton=1";

// V27 gave old registrations the empty blob. Use the exact stable alias
// assigned at V36. A later registration or sender gets a new link_source.
const SOURCE: &str = "SELECT b.enabled,b.removing,h.hello,
 coalesce(nullif(b.link_source,x''),a.registration),
 EXISTS(SELECT 1 FROM agent_investigator_ask WHERE bridge_id=b.bridge_id)
 FROM bridges b LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 LEFT JOIN hellos h ON h.bridge_id=b.bridge_id
 WHERE b.bridge_id=?1";

const DESTINATION: &str = "SELECT coalesce(nullif(b.link_source,x''),a.registration),
 b.enabled=1 AND b.removing=0 AND json_extract(h.hello,'$.state') IS 'ok',
 json_extract(h.hello,'$.account.id')
 FROM bridges b LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 LEFT JOIN hellos h ON h.bridge_id=b.bridge_id WHERE b.bridge_id=?1";

// Only channel scopes encode an unambiguous recipient. Skip labels,
// DMs and unrelated declarations. Bound the result before decoding it.
const CHANNELS: &str = "SELECT h.bridge_id,json_extract(h.hello,'$.account.id'),s.scope
 FROM hellos h JOIN bridges b ON b.bridge_id=h.bridge_id
 JOIN scopes s ON s.bridge_id=h.bridge_id
 WHERE json_extract(h.hello,'$.system')='slack' AND h.bridge_id<>?1
 AND b.enabled=1 AND b.removing=0 AND json_extract(h.hello,'$.state')='ok'
 AND json_extract(h.hello,'$.account.id') IS NOT NULL
 AND EXISTS(SELECT 1 FROM json_each(h.hello,'$.action_kinds') WHERE json_extract(value,'$.kind')='message.send')
 AND s.kind='channel' AND s.scope GLOB 'channel:[CG][0-9A-Z]*'
 AND substr(s.scope,9) NOT GLOB '*[^0-9A-Z]*' LIMIT ?2";

const SAVED: &str = "SELECT id,config,registration,channel_registration,retired
 FROM incident_searches WHERE bridge_id=?1";
const REMOVE: &str = "DELETE FROM incident_searches WHERE bridge_id=?1 AND id=?2";
const INSERT: &str = "INSERT INTO incident_searches
 (bridge_id,id,generation,saved_at,registration,config,channel_registration)
 SELECT ?1,?2,generation+1,?3,?4,?5,?6 FROM incident_epoch WHERE singleton=1";

fn corrupt() -> StoreError {
    StoreError::decode("incident settings", "invalid saved investigation")
}

fn conflict() -> CallError {
    CallError::Refused(ApiError::new(
        ApiErrorCode::Conflict,
        "Investigation settings changed. Refresh before saving.",
    ))
}

fn unavailable() -> CallError {
    CallError::Refused(ApiError::new(
        ApiErrorCode::Unavailable,
        "Investigation settings are unavailable for this bridge.",
    ))
}

fn revision(conn: &Connection, bridge: &BridgeId) -> Result<IncidentRevision, StoreError> {
    let (generation, settings): (i64, i64) = conn
        .prepare_cached(VERSION)?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut digest = Sha256::new();
    digest.update(bridge.as_str());
    digest.update([0]);
    digest.update(autonomy_revision(conn)?.as_str());
    digest.update(generation.to_be_bytes());
    digest.update(settings.to_be_bytes());
    crate::token::base64url(&digest.finalize())
        .try_into()
        .map_err(|_| corrupt())
}

fn channels(
    conn: &Connection,
    bridge: &BridgeId,
) -> Result<Option<Bounded<IncidentChannel, MAX_CHANNELS>>, StoreError> {
    let limit = i64::try_from(MAX_CHANNELS + 1).map_err(|_| corrupt())?;
    let mut stmt = conn.prepare_cached(CHANNELS)?;
    let mut rows = stmt.query(params![bridge.as_str(), limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        if out.len() == MAX_CHANNELS {
            return Ok(None);
        }
        let scope: String = row.get(2)?;
        out.push(IncidentChannel {
            bridge: row.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
            account: row.get::<_, String>(1)?.try_into().map_err(|_| corrupt())?,
            to: format!("slack:{scope}").try_into().map_err(|_| corrupt())?,
            scope: scope.try_into().map_err(|_| corrupt())?,
        });
    }
    out.sort_by(|a, b| (&a.bridge, &a.scope).cmp(&(&b.bridge, &b.scope)));
    Ok(Some(out.try_into().map_err(|_| corrupt())?))
}

struct Snapshot {
    view: IncidentSettings,
    registration: [u8; 16],
}

struct Destination {
    registration: [u8; 16],
    available: bool,
    account: Option<String>,
}

fn destination(conn: &Connection, id: &BridgeId) -> Result<Option<Destination>, StoreError> {
    Ok(conn
        .prepare_cached(DESTINATION)?
        .query_row([id.as_str()], |r| {
            Ok(Destination {
                registration: r.get(0)?,
                available: r.get(1)?,
                account: r.get(2)?,
            })
        })
        .optional()?)
}

fn problem(
    conn: &Connection,
    snapshot: &Snapshot,
    config: &IncidentConfig,
    channel_registration: Option<[u8; 16]>,
    retired: bool,
) -> Result<Option<IncidentProblem>, StoreError> {
    use IncidentProblem::*;
    let v = &snapshot.view;
    if v.source != IncidentSourceState::Ready {
        return Ok(Some(SourceUnavailable));
    }
    if !v.scopes.contains(&config.scope) {
        return Ok(Some(MissingScope));
    }
    if let Some(c) = &config.channel {
        let Some(d) = destination(conn, &c.bridge)? else {
            return Ok(Some(DestinationUnavailable));
        };
        if !d.available {
            return Ok(Some(DestinationUnavailable));
        }
        if d.account.as_deref() != Some(c.account.as_str()) {
            return Ok(Some(SenderChanged));
        }
        if channel_registration != Some(d.registration) {
            return Ok(Some(RegistrationChanged));
        }
        if !v.channels.contains(c) {
            return Ok(Some(MissingChannel));
        }
    }
    // A restored permission or a same-name replacement can look identical.
    Ok(retired.then_some(RegistrationChanged))
}

fn saved(conn: &Connection, snapshot: &Snapshot) -> Result<Option<IncidentMapping>, StoreError> {
    let mut stmt = conn.prepare_cached(SAVED)?;
    let mut rows = stmt.query([snapshot.view.bridge.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let config = serde_json::from_str(&row.get::<_, String>(1)?).map_err(|_| corrupt())?;
    let registration: [u8; 16] = row.get(2)?;
    let problem = if registration != snapshot.registration {
        Some(IncidentProblem::RegistrationChanged)
    } else {
        problem(
            conn,
            snapshot,
            &config,
            row.get(3)?,
            row.get::<_, Option<String>>(4)?.is_some(),
        )?
    };
    Ok(Some(IncidentMapping {
        id: row.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
        config,
        problem,
    }))
}

fn supported(h: &Hello) -> bool {
    h.system.as_str() == "splunk"
        && h.request_kinds.iter().any(|k| k.kind.as_str() == "search")
        && h.event_kinds
            .iter()
            .any(|k| matches!(k.as_str(), "alert.fired" | "query.threshold_breached"))
}

fn snapshot(
    conn: &Connection,
    bridge: &BridgeId,
    revision: IncidentRevision,
    budget: usize,
) -> Result<Snapshot, CallError> {
    use IncidentSourceState::*;
    let mut stmt = conn.prepare_cached(SOURCE)?;
    let mut rows = stmt.query([bridge.as_str()])?;
    let row = rows.next()?.ok_or_else(|| not_found("No such bridge."))?;
    let enabled: bool = row.get(0)?;
    let removing: bool = row.get(1)?;
    let hello = row
        .get::<_, Option<String>>(2)?
        .map(|s| serde_json::from_str::<Hello>(&s))
        .transpose()
        .map_err(|_| corrupt())?;
    let registration = row.get(3)?;
    let ask = row.get(4)?;
    let mut source = match &hello {
        _ if removing => Unavailable,
        _ if !enabled => Disabled,
        None => Unavailable,
        Some(h) if !supported(h) => Unsupported,
        Some(h) if h.state != BridgeState::Ok => Unavailable,
        Some(_) => Ready,
    };
    let mut scopes = Vec::new();
    if let Some(h) = hello.filter(|h| h.system.as_str() == "splunk") {
        scopes.extend(h.scopes.iter().map(|s| s.id.clone()));
        scopes.sort();
    }
    let choices = if source == Ready {
        channels(conn, bridge)?
    } else {
        Some(Bounded::new())
    };
    if choices.is_none() {
        source = TooManyDestinations;
        scopes.clear();
    }
    let mut result = Snapshot {
        registration,
        view: IncidentSettings {
            bridge: bridge.clone(),
            revision,
            ask,
            source,
            scopes: scopes.try_into().map_err(|_| corrupt())?,
            channels: choices.unwrap_or_default(),
            saved: None,
        },
    };
    result.view.saved = saved(conn, &result)?;
    // Never expose a prefix as the choice set. Preserve the exact saved
    // id and config so Remove still works without a valid picker.
    if json_len(&result.view) > budget || result.view.check().is_err() {
        result.view.source = Unavailable;
        result.view.scopes = Bounded::new();
        result.view.channels = Bounded::new();
        result.view.saved = saved(conn, &result)?;
    }
    result.view.check().map_err(|_| corrupt())?;
    if json_len(&result.view) > budget {
        return Err(unavailable());
    }
    Ok(result)
}

impl Store {
    /// Read all settings and the Investigator ask policy in one snapshot.
    pub fn incident_settings(
        &self,
        request: &GetIncidentSettings,
    ) -> Result<IncidentSettings, CallError> {
        self.incident_settings_with_budget(request, MAX_INBOX_BYTES)
    }

    pub(in crate::store) fn incident_settings_with_budget(
        &self,
        request: &GetIncidentSettings,
        budget: usize,
    ) -> Result<IncidentSettings, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let token = revision(&tx, &request.bridge)?;
        let view = snapshot(&tx, &request.bridge, token, budget)?.view;
        tx.commit()?;
        Ok(view)
    }

    /// Apply one guarded decision. Neither the incoming search nor the
    /// optional Slack destination is used to issue a request here.
    pub fn apply_incident_settings(
        &mut self,
        request: &ApplyIncidentSettings,
        now: jiff::Timestamp,
    ) -> Result<IncidentSettings, CallError> {
        Ok(self.apply_incident_settings_with_changes(request, now)?.0)
    }

    /// [`Self::apply_incident_settings`], also returning any On-call pin rested because its
    /// saved search was removed or replaced.
    pub fn apply_incident_settings_with_changes(
        &mut self,
        request: &ApplyIncidentSettings,
        now: jiff::Timestamp,
    ) -> Result<(IncidentSettings, Vec<PinsChange>), CallError> {
        request.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bridge = &request.bridge;
        let token = revision(&tx, bridge)?;
        if token != request.revision {
            return Err(conflict());
        }
        let current = snapshot(&tx, bridge, token, MAX_INBOX_BYTES)?;
        let previous = match &request.change {
            IncidentChange::Set { replace, .. } => replace.as_ref(),
            IncidentChange::Remove { id } => Some(id),
        };
        if current.view.saved.as_ref().map(|m| &m.id) != previous {
            return Err(conflict());
        }
        if matches!(request.change, IncidentChange::Set { .. })
            && current.view.source != IncidentSourceState::Ready
        {
            return Err(unavailable());
        }
        current.view.check_change(request).map_err(invalid_all)?;
        let mut pins = Vec::new();
        if let Some(id) = previous {
            if tx
                .prepare_cached(REMOVE)?
                .execute(params![bridge.as_str(), id.as_str()])?
                != 1
            {
                return Err(conflict());
            }
            super::pins::rest_oncall_key(&tx, id, None, now, &mut pins)?;
        }
        if let IncidentChange::Set { config, .. } = &request.change {
            let channel = if let Some(c) = &config.channel {
                Some(
                    destination(&tx, &c.bridge)?
                        .ok_or_else(unavailable)?
                        .registration,
                )
            } else {
                None
            };
            let id = crate::ids::incident_mapping_id(now)?;
            let json = serde_json::to_string(config).map_err(|_| corrupt())?;
            tx.prepare_cached(INSERT)?.execute(params![
                bridge.as_str(),
                id.as_str(),
                super::now_ns(now)?,
                current.registration,
                json,
                channel
            ])?;
        }
        let after = snapshot(&tx, bridge, revision(&tx, bridge)?, MAX_INBOX_BYTES)?.view;
        request.check_result(&after).map_err(|_| unavailable())?;
        tx.commit()?;
        Ok((after, pins))
    }
}

#[test]
fn incident_settings_look_up_one_registration_or_declared_slack_senders() {
    let s = super::tests::blank();
    for sql in [
        SOURCE,
        DESTINATION,
        CHANNELS,
        VERSION,
        SAVED,
        REMOVE,
        INSERT,
        "UPDATE incident_searches SET retired='channel' WHERE json_extract(config,'$.channel.bridge')=?1 AND retired IS NULL",
    ] {
        let mut st = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = st
            .query_map(
                rusqlite::params_from_iter(vec![0; st.parameter_count()]),
                |r| r.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH ")
                && !plan.contains("TEMP B-TREE")
                && !plan
                    .lines()
                    .any(|l| l.starts_with("SCAN ") && !l.contains("VIRTUAL TABLE")),
            "{sql}\n{plan}"
        );
    }
}
