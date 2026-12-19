//! Settings → Agents. A put replaces the whole form. A bridge removal invalidates the
//! revision even if its id is reused before the person saves the form.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::agents::settings::{
    AgentSettings, PutAgentSettings, RoleSettings, TotalSettings, TriageTiming,
};
use armageddon_proto::local_api::proposals::AgentRole;
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{AgentsError, conflict, invalid};
use crate::store::{Store, StoreError};

#[derive(Serialize, Deserialize)]
struct Limits {
    roles: Vec<RoleSettings>,
    total: TotalSettings,
    #[serde(default)]
    triage_timing: TriageTiming,
}

fn defaults() -> Result<Limits, StoreError> {
    let mut roles = Vec::new();
    for role in AgentRole::ALL {
        use AgentRole::*;
        let (model, at_once) = match role {
            Triage | Summarize => ("haiku", 1),
            Drafter => ("opus", 3),
            Assistant | Coder => ("opus", 1),
            Investigator | Reviewer => ("opus", 2),
        };
        roles.push(RoleSettings {
            role,
            model: model.parse().map_err(|e| StoreError::decode("model", e))?,
            at_once,
            per_run_micros: None,
            per_day_micros: None,
        });
    }
    Ok(Limits {
        roles,
        total: TotalSettings {
            at_once: 6,
            per_day_micros: None,
        },
        triage_timing: TriageTiming::default(),
    })
}

pub(super) const GET: &str = "SELECT revision, limits FROM agent_settings WHERE singleton = 1";
pub(super) const ASK: &str = "SELECT bridge_id FROM agent_investigator_ask ORDER BY bridge_id";
pub(super) const REGISTERED: &str = "SELECT 1 FROM bridges WHERE bridge_id = ?1 AND removing = 0";
pub(super) const PUT: &str = "UPDATE agent_settings SET revision = revision + 1, limits = ?2
    WHERE singleton = 1 AND revision = ?1 AND revision < 4294967295";

fn limits(conn: &Connection) -> Result<(u32, Limits), StoreError> {
    let (revision, json): (u32, Option<String>) = conn
        .prepare_cached(GET)?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let limits: Limits = match json {
        None => defaults()?,
        Some(json) => {
            serde_json::from_str(&json).map_err(|e| StoreError::decode("agent settings", e))?
        }
    };
    Ok((revision, limits))
}

pub(super) fn reviewing(conn: &Connection) -> Result<bool, StoreError> {
    Ok(reviewer(conn)?.is_some())
}

pub(super) fn reviewer(conn: &Connection) -> Result<Option<RoleSettings>, StoreError> {
    Ok(limits(conn)?
        .1
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Reviewer && r.at_once > 0))
}

/// The Coder's settings and the revision they are at, while it may run (at once > 0).
pub(super) fn coder(conn: &Connection) -> Result<Option<(u32, RoleSettings)>, StoreError> {
    let (revision, limits) = limits(conn)?;
    Ok(limits
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Coder && r.at_once > 0)
        .map(|r| (revision, r)))
}

pub(super) fn summarizer(conn: &Connection) -> Result<Option<RoleSettings>, StoreError> {
    let (_, limits) = limits(conn)?;
    Ok(limits
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Summarize && r.at_once > 0 && limits.total.at_once > 0))
}

pub(super) fn read(conn: &Connection) -> Result<AgentSettings, StoreError> {
    let (revision, limits) = limits(conn)?;
    let investigator_ask = conn
        .prepare_cached(ASK)?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|id| BridgeId::try_from(id?).map_err(|e| StoreError::decode("bridge id", e)))
        .collect::<Result<_, _>>()?;
    let put = PutAgentSettings {
        settings: AgentSettings {
            revision,
            roles: limits.roles,
            total: limits.total,
            investigator_ask,
            triage_timing: limits.triage_timing,
        },
    };
    put.check()
        .map_err(|_| StoreError::decode("agent settings", "invalid stored limits"))?;
    Ok(put.settings)
}

impl Store {
    /// The settings at one revision, including the bridges whose reads must be approved.
    pub fn agent_settings(&self) -> Result<AgentSettings, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let settings = read(&tx)?;
        tx.commit()?;
        Ok(settings)
    }

    /// Saves the entire form if its revision still holds and its bridges still exist.
    pub fn put_agent_settings(
        &mut self,
        put: &PutAgentSettings,
    ) -> Result<AgentSettings, AgentsError> {
        put.check().map_err(|problems| {
            invalid(
                "settings",
                problems
                    .into_iter()
                    .map(|p| format!("{}: {}", p.path, p.message))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        })?;
        let s = &put.settings;
        let mut roles = s.roles.clone();
        roles.sort_by_key(|r| AgentRole::ALL.iter().position(|role| *role == r.role));
        let limits = serde_json::to_string(&Limits {
            roles,
            total: s.total.clone(),
            triage_timing: s.triage_timing.clone(),
        })
        .map_err(|e| StoreError::decode("agent settings", e))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx
            .prepare_cached(PUT)?
            .execute(params![s.revision, limits])?
            == 0
        {
            return Err(conflict(
                "agent settings changed or their revision is exhausted",
            ));
        }
        if summarizer(&tx)?.is_none() {
            tx.execute("DELETE FROM commitment_intake WHERE stage<>'published'", [])?;
        }
        if !reviewing(&tx)? {
            tx.execute("UPDATE review_intake SET stage='stale',waiting=NULL WHERE stage IN ('intake','work','waiting','ready')",[])?;
        }
        tx.execute("DELETE FROM agent_investigator_ask", [])?;
        for bridge in &s.investigator_ask {
            if !tx.prepare_cached(REGISTERED)?.exists([bridge.as_str()])? {
                return Err(conflict(format!(
                    "bridge {bridge} is missing or being removed"
                )));
            }
            tx.prepare_cached("INSERT INTO agent_investigator_ask (bridge_id) VALUES (?1)")?
                .execute([bridge.as_str()])?;
        }
        let settings = read(&tx)?;
        tx.commit()?;
        Ok(settings)
    }
}
