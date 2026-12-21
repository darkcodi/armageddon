//! Global tool & MCP settings (`tool_settings`) and per-workstream overrides
//! (`workstream_tool_overrides`).

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::tools::{
    PutToolSettings, SetWorkstreamTools, ToolPolicy, ToolPolicyOverride,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AgentsError, conflict, from_col, invalid, u64_col};
use crate::store::proposals::{CallError, invalid_all, not_found};
use crate::store::time::to_ns;
use crate::store::{Store, StoreError};

fn read_global(conn: &Connection) -> Result<(u64, ToolPolicy), StoreError> {
    let (revision, raw): (i64, String) = conn
        .prepare_cached("SELECT revision, policy_json FROM tool_settings WHERE singleton = 1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let policy: ToolPolicy =
        serde_json::from_str(&raw).map_err(|e| StoreError::decode("tool_settings.policy", e))?;
    Ok((
        from_col(revision, "tool_settings.revision")?,
        policy.normalized(),
    ))
}

fn read_override(conn: &Connection, id: &WorkstreamId) -> Result<ToolPolicyOverride, StoreError> {
    let raw: Option<String> = conn
        .prepare_cached(
            "SELECT override_json FROM workstream_tool_overrides WHERE workstream_id = ?1",
        )?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    match raw {
        None => Ok(ToolPolicyOverride::default()),
        Some(json) => serde_json::from_str(&json)
            .map_err(|e| StoreError::decode("workstream_tool_overrides.override_json", e)),
    }
}

/// Counts active per-workstream tool/MCP overrides for [`WorkstreamHead::tool_overrides_count`].
pub(in crate::store) fn override_count(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<u32, StoreError> {
    let ov = read_override(conn, id)?;
    Ok(u32::try_from(ov.override_count()).unwrap_or(u32::MAX))
}

fn workstream_exists(conn: &Connection, id: &WorkstreamId) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
        .exists([id.as_str()])?)
}

impl Store {
    /// Reads global Settings → Tools `(revision, policy)`.
    pub fn tool_settings(&self) -> Result<(u64, ToolPolicy), AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let out = read_global(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Saves global Settings → Tools if `put.revision` still matches.
    pub fn put_tool_settings(
        &mut self,
        put: &PutToolSettings,
    ) -> Result<(u64, ToolPolicy), AgentsError> {
        put.check().map_err(|problems| {
            invalid(
                "policy",
                problems
                    .into_iter()
                    .map(|p| format!("{}: {}", p.path, p.message))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        })?;
        let rev = u64_col(put.revision, "revision")?;
        let normalized = put.policy.normalized();
        let json = serde_json::to_string(&normalized)
            .map_err(|e| StoreError::decode("tool_settings.policy", e))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx
            .prepare_cached(
                "UPDATE tool_settings
                 SET policy_json = ?2, revision = revision + 1
                 WHERE singleton = 1 AND revision = ?1 AND revision < 4294967295",
            )?
            .execute(params![rev, json])?;
        if changed == 0 {
            return Err(conflict(
                "tool settings changed or their revision is exhausted",
            ));
        }
        let saved = read_global(&tx)?;
        tx.commit()?;
        Ok(saved)
    }

    /// Reads one workstream's overrides and global policy together.
    pub fn workstream_tool_overrides(
        &self,
        id: &WorkstreamId,
    ) -> Result<(ToolPolicy, ToolPolicyOverride), CallError> {
        let tx = self.conn.unchecked_transaction()?;
        if !workstream_exists(&tx, id)? {
            return Err(not_found(format!("no workstream {id}")));
        }
        let (_, global) = read_global(&tx)?;
        let overrides = read_override(&tx, id)?;
        tx.commit()?;
        Ok((global, overrides))
    }

    /// Replaces one workstream's tool & MCP overrides.
    pub fn set_workstream_tool_overrides(
        &mut self,
        set: &SetWorkstreamTools,
        now: jiff::Timestamp,
    ) -> Result<(ToolPolicy, ToolPolicyOverride), CallError> {
        if let Err(problems) = set.check() {
            return Err(invalid_all(problems));
        }
        let ts = armageddon_proto::Timestamp::from(now);
        let at = to_ns(ts).ok_or(StoreError::Clock(ts))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !workstream_exists(&tx, &set.id)? {
            return Err(not_found(format!("no workstream {}", set.id)));
        }
        let normalized = set.overrides.normalized();
        if normalized.is_empty() {
            tx.prepare_cached("DELETE FROM workstream_tool_overrides WHERE workstream_id = ?1")?
                .execute([set.id.as_str()])?;
        } else {
            let json = serde_json::to_string(&normalized)
                .map_err(|e| StoreError::decode("workstream_tool_overrides.override_json", e))?;
            tx.prepare_cached(
                "INSERT INTO workstream_tool_overrides (workstream_id, override_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (workstream_id)
                 DO UPDATE SET override_json = excluded.override_json, updated_at = excluded.updated_at",
            )?
            .execute(params![set.id.as_str(), json, at])?;
        }
        tx.prepare_cached("UPDATE workstreams SET updated_at = max(updated_at, ?2) WHERE id = ?1")?
            .execute(params![set.id.as_str(), at])?;
        let (_, global) = read_global(&tx)?;
        let overrides = read_override(&tx, &set.id)?;
        tx.commit()?;
        Ok((global, overrides))
    }

    /// Resolves the effective [`ToolPolicy`] for `ws_id` (global merged with workstream overrides,
    /// or global alone if `ws_id` is `None`).
    pub fn effective_tool_policy(
        &self,
        ws_id: Option<&WorkstreamId>,
    ) -> Result<ToolPolicy, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let (_, global) = read_global(&tx)?;
        let effective = match ws_id {
            Some(id) => global.resolve(&read_override(&tx, id)?),
            None => global,
        };
        tx.commit()?;
        Ok(effective)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use armageddon_proto::local_api::tools::{
        ConfigurableTool, PutToolSettings, SetWorkstreamTools, ToolMode, ToolPolicy,
        ToolPolicyOverride,
    };
    use armageddon_proto::local_api::workstreams::{
        CreateWorkstream, DeleteWorkstream, GetWorkstream, Priority,
    };

    use crate::store::Store;
    use crate::store::schema::MIGRATIONS;

    fn now() -> jiff::Timestamp {
        "2026-12-21T10:00:00Z".parse().unwrap()
    }

    fn make_ws(store: &mut Store) -> armageddon_proto::local_api::WorkstreamId {
        let (head, _) = store
            .create_workstream(
                &CreateWorkstream {
                    key: "ws-tool-test".parse().unwrap(),
                    title: "Tool test".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: Vec::new(),
                    links: Vec::new(),
                },
                now(),
            )
            .unwrap();
        head.id
    }

    #[test]
    fn global_settings_round_trip_and_reject_stale_revision() {
        let mut store = Store::open_in_memory().unwrap();
        let (rev, policy) = store.tool_settings().unwrap();
        assert_eq!(rev, 0);
        assert!(policy.is_empty());

        let mut next = ToolPolicy::default();
        next.set_builtin(ConfigurableTool::Bash, ToolMode::Ask);
        next.set_builtin(ConfigurableTool::WebSearch, ToolMode::Allow);
        next.set_mcp("linear", ToolMode::Ask);
        let (rev1, saved) = store
            .put_tool_settings(&PutToolSettings {
                revision: rev,
                policy: next.clone(),
            })
            .unwrap();
        assert_eq!(rev1, 1);
        assert_eq!(saved, next);

        // Stale revision fails with Conflict.
        let err = store
            .put_tool_settings(&PutToolSettings {
                revision: 0,
                policy: ToolPolicy::default(),
            })
            .unwrap_err();
        assert!(matches!(err, crate::store::AgentsError::Conflict(_)));

        // Reserved MCP name is rejected.
        let mut bad = ToolPolicy::default();
        bad.set_mcp("armageddon", ToolMode::Allow);
        let err = store
            .put_tool_settings(&PutToolSettings {
                revision: rev1,
                policy: bad,
            })
            .unwrap_err();
        assert!(matches!(err, crate::store::AgentsError::Invalid { .. }));
    }

    #[test]
    fn workstream_overrides_merge_count_reset_and_cascade() {
        let mut store = Store::open_in_memory().unwrap();
        let ws = make_ws(&mut store);

        let mut global = ToolPolicy::default();
        global.set_builtin(ConfigurableTool::Bash, ToolMode::Ask);
        global.set_mcp("linear", ToolMode::Ask);
        store
            .put_tool_settings(&PutToolSettings {
                revision: 0,
                policy: global,
            })
            .unwrap();

        let mut ov = ToolPolicyOverride::default();
        ov.set_builtin(ConfigurableTool::Bash, Some(ToolMode::Off));
        ov.set_builtin(ConfigurableTool::WebFetch, Some(ToolMode::Allow));
        ov.set_mcp("linear", Some(ToolMode::Allow));
        store
            .set_workstream_tool_overrides(
                &SetWorkstreamTools {
                    id: ws.clone(),
                    overrides: ov.clone(),
                },
                now(),
            )
            .unwrap();

        let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
        assert_eq!(page.head.tool_overrides_count, 3);

        let eff = store.effective_tool_policy(Some(&ws)).unwrap();
        assert_eq!(eff.builtin_mode(ConfigurableTool::Bash), ToolMode::Off);
        assert_eq!(
            eff.builtin_mode(ConfigurableTool::WebFetch),
            ToolMode::Allow
        );
        assert_eq!(eff.mcp_mode("linear"), ToolMode::Allow);

        // Resetting clears the count and returns to global defaults.
        store
            .set_workstream_tool_overrides(
                &SetWorkstreamTools {
                    id: ws.clone(),
                    overrides: ToolPolicyOverride::default(),
                },
                now(),
            )
            .unwrap();
        let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
        assert_eq!(page.head.tool_overrides_count, 0);
        let eff = store.effective_tool_policy(Some(&ws)).unwrap();
        assert_eq!(eff.builtin_mode(ConfigurableTool::Bash), ToolMode::Ask);
        assert_eq!(eff.mcp_mode("linear"), ToolMode::Ask);

        // Re-add override and verify deleting the workstream cascades cleanly.
        store
            .set_workstream_tool_overrides(
                &SetWorkstreamTools {
                    id: ws.clone(),
                    overrides: ov,
                },
                now(),
            )
            .unwrap();
        store
            .delete_workstream(&DeleteWorkstream { id: ws.clone() }, now())
            .unwrap();
        let rows: i64 = store
            .connection()
            .query_row("SELECT count(*) FROM workstream_tool_overrides", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn v2_database_migrates_cleanly_to_v3() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("migrate.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "application_id", crate::store::schema::APPLICATION_ID)
                .unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute_batch(MIGRATIONS[1]).unwrap();
            conn.pragma_update(None, "user_version", 2i64).unwrap();
        }
        let store = Store::open(&path).unwrap();
        let (rev, policy) = store.tool_settings().unwrap();
        assert_eq!(rev, 0);
        assert!(policy.is_empty());
    }
}
