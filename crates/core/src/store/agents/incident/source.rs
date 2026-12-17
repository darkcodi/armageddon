//! Re-read the exact source, not the settings picker's global choice list.
use super::*;
use crate::store::agents::settings;
use armageddon_proto::{BridgeState, Hello, local_api::proposals::AgentRole};

pub(super) struct Source {
    pub registration: [u8; 16],
    pub identity: Vec<u8>,
    pub since: i64,
    pub after_scan: i64,
    pub complete_until: Option<i64>,
    pub interval: Option<u32>,
    pub settings: AgentSettings,
    pub mapping: Option<IncidentSearch>,
}

pub(super) const SOURCE: &str = "SELECT b.link_source,coalesce(nullif(b.link_source,x''),a.registration),
 max(w.since,s.declared_at,b.watched_since),w.after_scan,s.interval_seconds,h.hello,w.complete_until
 FROM bridges b JOIN hellos h ON h.bridge_id=b.bridge_id
 LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 JOIN scopes s ON s.bridge_id=b.bridge_id JOIN incident_watches w ON w.bridge_id=b.bridge_id AND w.scope=s.scope
 JOIN events e ON e.bridge_id=b.bridge_id AND e.link_source=b.link_source AND e.scope=s.scope
 WHERE b.bridge_id=?1 AND s.scope=?2 AND e.id=?3 AND b.enabled=1 AND b.removing=0
 AND e.occurred_at>=max(w.since,s.declared_at,b.watched_since)";

const SEARCH: &str =
    "SELECT id,generation,config,channel_registration,retired,registration,saved_at
 FROM incident_searches WHERE bridge_id=?1";
// The exact route, not its availability. An outage only withholds the
// post at finish. It never stops the search or the local report.
pub(super) const CHANNEL: &str = "SELECT 1 FROM bridges b JOIN hellos h ON h.bridge_id=b.bridge_id
 LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 JOIN scopes s ON s.bridge_id=b.bridge_id WHERE b.bridge_id=?1 AND b.enabled=1 AND b.removing=0
 AND coalesce(nullif(b.link_source,x''),a.registration)=?2
 AND json_extract(h.hello,'$.system')='slack' AND json_extract(h.hello,'$.account.id')=?3 AND s.scope=?4 AND s.kind='channel'
 AND EXISTS(SELECT 1 FROM json_each(h.hello,'$.action_kinds') WHERE json_extract(value,'$.kind')='message.send')";

pub(super) fn current(
    conn: &Connection,
    bridge: &BridgeId,
    e: &Event,
) -> Result<Option<Source>, StoreError> {
    let Some(scope) = &e.scope else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(SOURCE)?;
    let mut rows = stmt.query(params![bridge.as_str(), scope.as_str(), e.id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let hello: Hello = serde_json::from_str(&row.get::<_, String>(5)?).map_err(|_| corrupt())?;
    if hello.system.as_str() != "splunk"
        || hello.state != BridgeState::Ok
        || !hello.event_kinds.iter().any(|k| k == &e.kind)
    {
        return Ok(None);
    }
    let settings = match settings::read(conn) {
        Ok(s) => s,
        Err(
            StoreError::Decode { .. } | StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows),
        ) => return Ok(None),
        Err(e) => return Err(e),
    };
    if settings.total.at_once == 0
        || !settings
            .roles
            .iter()
            .any(|r| r.role == AgentRole::Investigator && r.at_once > 0)
    {
        return Ok(None);
    }
    let mut source = Source {
        identity: row.get(0)?,
        registration: row.get(1)?,
        since: row.get(2)?,
        after_scan: row.get(3)?,
        interval: row.get(4)?,
        complete_until: row.get(6)?,
        settings,
        mapping: None,
    };
    let mut stmt = conn.prepare_cached(SEARCH)?;
    let mut rows = stmt.query([bridge.as_str()])?;
    if let Some(row) = rows.next()? {
        let Ok(config) = serde_json::from_str::<IncidentConfig>(&row.get::<_, String>(2)?) else {
            return Ok(None);
        };
        if config.subject == e.subject && config.scope == *scope {
            if row.get::<_, Option<String>>(4)?.is_some()
                || row.get::<_, [u8; 16]>(5)? != source.registration
                || ns(e.occurred_at)? < row.get::<_, i64>(6)?
                || !hello
                    .request_kinds
                    .iter()
                    .any(|k| k.kind.as_str() == "search")
            {
                return Ok(None);
            }
            let channel_registration = row.get::<_, Option<[u8; 16]>>(3)?;
            if let Some(c) = &config.channel
                && !conn.prepare_cached(CHANNEL)?.exists(params![
                    c.bridge.as_str(),
                    channel_registration,
                    c.account.as_str(),
                    c.scope.as_str()
                ])?
            {
                return Ok(None);
            }
            source.mapping = Some(IncidentSearch {
                id: row.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
                revision: NonZeroU64::new(super::super::from_col(row.get(1)?, "mapping revision")?)
                    .ok_or_else(corrupt)?,
                config,
                channel_registration,
            });
        }
    }
    Ok(Some(source))
}

pub(super) struct Binding {
    registration: [u8; 16],
    since: i64,
    revision: u32,
    mapping: Option<String>,
    generation: Option<i64>,
    pub confirmed: bool,
    pub workstream: Option<String>,
}

pub(super) fn binding(
    conn: &Connection,
    seq: i64,
    stage: &str,
    at: Timestamp,
) -> Result<Option<Binding>, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT registration,watched_since,settings_revision,mapping,generation,
      confirmed IS NOT NULL,workstream FROM incident_intake
      WHERE seq=?1 AND stage=?2 AND expires>?3 AND occurred_at<=?3
      AND EXISTS(SELECT 1 FROM events e WHERE e.change_seq=incident_intake.seq
        AND e.bridge_id=incident_intake.bridge_id AND e.id=incident_intake.event_id
        AND e.revision=incident_intake.revision AND e.scope=incident_intake.scope
        AND e.subject=incident_intake.subject AND e.occurred_at=incident_intake.occurred_at
        AND e.deleted=0 AND (e.request_id IS NULL OR ?2='ready') AND e.received_at<=?3 AND e.observed_at<=?3)",
        )?
        .query_row(params![seq, stage, ns(at)?], |r| {
            Ok(Binding {
                registration: r.get(0)?,
                since: r.get(1)?,
                revision: r.get(2)?,
                mapping: r.get(3)?,
                generation: r.get(4)?,
                confirmed: r.get(5)?,
                workstream: r.get(6)?,
            })
        })
        .optional()?)
}

pub(super) fn verified(
    conn: &Connection,
    bridge: &BridgeId,
    e: &Event,
    b: &Binding,
) -> Result<Option<Source>, StoreError> {
    Ok(current(conn, bridge, e)?.filter(|s| {
        s.registration == b.registration
            && s.since == b.since
            && s.settings.revision == b.revision
            && s.mapping.as_ref().map(|m| m.id.as_str()) == b.mapping.as_deref()
            && s.mapping.as_ref().map(|m| m.revision.get())
                == b.generation.and_then(|g| u64::try_from(g).ok())
    }))
}
