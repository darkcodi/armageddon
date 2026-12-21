//! Settings → Agents: singleton row for Categorizer, Lead, Subagent, and global totals.

use armageddon_proto::local_api::agents::settings::{
    AgentSettings, CategorizerSettings, LeadSettings, PutAgentSettings, SubagentSettings,
    TotalSettings, TriageTiming,
};
use armageddon_proto::local_api::ids::ModelName;
use rusqlite::{Connection, TransactionBehavior, params};

use super::{AgentsError, conflict, from_col, invalid, u64_col};
use crate::store::{Store, StoreError};

const SELECT_SQL: &str = "SELECT
  categorizer_model, categorizer_debounce_s, categorizer_cooldown_s,
  categorizer_fast_lane_cooldown_s, categorizer_notes,
  lead_default_model, lead_per_run_micros, lead_per_day_micros,
  subagent_default_model, subagent_at_once, subagent_per_run_micros, subagent_per_day_micros,
  total_at_once, total_per_day_micros, revision
FROM agent_settings WHERE singleton = 1";

const UPDATE_SQL: &str = "UPDATE agent_settings SET
  categorizer_model = ?2,
  categorizer_debounce_s = ?3,
  categorizer_cooldown_s = ?4,
  categorizer_fast_lane_cooldown_s = ?5,
  categorizer_notes = ?6,
  lead_default_model = ?7,
  lead_per_run_micros = ?8,
  lead_per_day_micros = ?9,
  subagent_default_model = ?10,
  subagent_at_once = ?11,
  subagent_per_run_micros = ?12,
  subagent_per_day_micros = ?13,
  total_at_once = ?14,
  total_per_day_micros = ?15,
  revision = revision + 1
WHERE singleton = 1 AND revision = ?1 AND revision < 4294967295";

fn model(raw: String, what: &'static str) -> Result<ModelName, StoreError> {
    raw.parse().map_err(|e| StoreError::decode(what, e))
}

fn opt_u64(v: Option<i64>, what: &'static str) -> Result<Option<u64>, StoreError> {
    v.map(|x| from_col(x, what)).transpose()
}

pub(super) fn read(conn: &Connection) -> Result<AgentSettings, StoreError> {
    let settings = conn.prepare_cached(SELECT_SQL)?.query_row([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, u32>(9)?,
            r.get::<_, Option<i64>>(10)?,
            r.get::<_, Option<i64>>(11)?,
            r.get::<_, u32>(12)?,
            r.get::<_, Option<i64>>(13)?,
            r.get::<_, i64>(14)?,
        ))
    })?;
    let (
        cat_model,
        debounce_s,
        cooldown_s,
        fast_lane_s,
        notes,
        lead_model,
        lead_run,
        lead_day,
        sub_model,
        sub_at_once,
        sub_run,
        sub_day,
        total_at_once,
        total_day,
        revision,
    ) = settings;

    let out = AgentSettings {
        revision: from_col(revision, "agent_settings.revision")?,
        categorizer: CategorizerSettings {
            model: model(cat_model, "categorizer_model")?,
            timing: TriageTiming {
                debounce_seconds: from_col(debounce_s, "categorizer_debounce_s")?,
                cooldown_seconds: from_col(cooldown_s, "categorizer_cooldown_s")?,
                fast_lane_cooldown_seconds: opt_u64(
                    fast_lane_s,
                    "categorizer_fast_lane_cooldown_s",
                )?,
            },
            notes,
        },
        lead: LeadSettings {
            default_model: model(lead_model, "lead_default_model")?,
            per_run_micros: opt_u64(lead_run, "lead_per_run_micros")?,
            per_day_micros: opt_u64(lead_day, "lead_per_day_micros")?,
        },
        subagent: SubagentSettings {
            default_model: model(sub_model, "subagent_default_model")?,
            at_once: sub_at_once,
            per_run_micros: opt_u64(sub_run, "subagent_per_run_micros")?,
            per_day_micros: opt_u64(sub_day, "subagent_per_day_micros")?,
        },
        total: TotalSettings {
            at_once: total_at_once,
            per_day_micros: opt_u64(total_day, "total_per_day_micros")?,
        },
    };
    PutAgentSettings {
        settings: out.clone(),
    }
    .check()
    .map_err(|_| StoreError::decode("agent settings", "invalid stored settings"))?;
    Ok(out)
}

impl Store {
    /// Reads Settings → Agents at its current revision.
    pub fn agent_settings(&self) -> Result<AgentSettings, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let settings = read(&tx)?;
        tx.commit()?;
        Ok(settings)
    }

    /// Saves Settings → Agents if its revision still matches.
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
        let rev = u64_col(s.revision, "revision")?;
        let debounce_s = u64_col(
            s.categorizer.timing.debounce_seconds,
            "categorizer.timing.debounce_seconds",
        )?;
        let cooldown_s = u64_col(
            s.categorizer.timing.cooldown_seconds,
            "categorizer.timing.cooldown_seconds",
        )?;
        let fast_lane_s = s
            .categorizer
            .timing
            .fast_lane_cooldown_seconds
            .map(|v| u64_col(v, "categorizer.timing.fast_lane_cooldown_seconds"))
            .transpose()?;
        let lead_run = s
            .lead
            .per_run_micros
            .map(|v| u64_col(v, "lead.per_run_micros"))
            .transpose()?;
        let lead_day = s
            .lead
            .per_day_micros
            .map(|v| u64_col(v, "lead.per_day_micros"))
            .transpose()?;
        let sub_run = s
            .subagent
            .per_run_micros
            .map(|v| u64_col(v, "subagent.per_run_micros"))
            .transpose()?;
        let sub_day = s
            .subagent
            .per_day_micros
            .map(|v| u64_col(v, "subagent.per_day_micros"))
            .transpose()?;
        let total_day = s
            .total
            .per_day_micros
            .map(|v| u64_col(v, "total.per_day_micros"))
            .transpose()?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.prepare_cached(UPDATE_SQL)?.execute(params![
            rev,
            s.categorizer.model.as_str(),
            debounce_s,
            cooldown_s,
            fast_lane_s,
            s.categorizer.notes,
            s.lead.default_model.as_str(),
            lead_run,
            lead_day,
            s.subagent.default_model.as_str(),
            s.subagent.at_once,
            sub_run,
            sub_day,
            s.total.at_once,
            total_day,
        ])?;
        if changed == 0 {
            return Err(conflict(
                "agent settings changed or their revision is exhausted",
            ));
        }
        let settings = read(&tx)?;
        tx.commit()?;
        Ok(settings)
    }
}
