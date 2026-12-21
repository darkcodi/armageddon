//! Plain-English guidelines for agents (`guidelines` table).
//!
//! Guidelines are partitioned into two scopes:
//! - [`GuidelineScope::Categorizer`]: injected only into the Categorizer.
//! - [`GuidelineScope::General`]: injected into Workstream Leads and Subagents.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::guidelines::{
    CreateGuideline, Guideline, GuidelineList, GuidelineScope, MAX_GUIDELINES, UpdateGuideline,
};
use armageddon_proto::local_api::ids::GuidelineId;
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::proposals::{invalid_all, not_found};
use super::time::{from_ns, to_ns};
use super::{CallError, Store, StoreError};

const COLUMNS: &str = "id, scope, name, text, enabled, created_at, updated_at";

fn ns(at: Timestamp) -> Result<i64, StoreError> {
    to_ns(at).ok_or(StoreError::Clock(at))
}

fn conflict(message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(f, _)
            if f.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

fn parse_scope(text: &str) -> Result<GuidelineScope, StoreError> {
    match text {
        "categorizer" => Ok(GuidelineScope::Categorizer),
        "general" => Ok(GuidelineScope::General),
        other => Err(StoreError::decode("guideline scope", other)),
    }
}

fn read_row(row: &Row<'_>) -> Result<Guideline, StoreError> {
    let id = row
        .get::<_, String>(0)?
        .parse::<GuidelineId>()
        .map_err(|e| StoreError::decode("guideline id", e))?;
    let scope = parse_scope(&row.get::<_, String>(1)?)?;
    let name: String = row.get(2)?;
    let text: String = row.get(3)?;
    let enabled: bool = row.get(4)?;
    let created_at = from_ns(row.get(5)?);
    let updated_at = from_ns(row.get(6)?);
    Ok(Guideline {
        id,
        scope,
        name,
        text,
        enabled,
        created_at,
        updated_at,
    })
}

fn load_by_id(conn: &Connection, id: &GuidelineId) -> Result<Option<Guideline>, StoreError> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM guidelines WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(read_row(row)))
        .optional()?
        .transpose()
}

pub(crate) fn insert_guideline_in(
    tx: &Connection,
    p: &CreateGuideline,
    now: Timestamp,
) -> Result<Guideline, CallError> {
    p.check().map_err(invalid_all)?;
    let at = ns(now)?;
    let existing: i64 = tx.query_row("SELECT count(*) FROM guidelines", [], |r| r.get(0))?;
    if usize::try_from(existing).unwrap_or(usize::MAX) >= MAX_GUIDELINES {
        return Err(conflict(format!("at most {MAX_GUIDELINES} guidelines")));
    }
    let id = crate::ids::guideline_id(now.as_jiff()).map_err(StoreError::from)?;
    let res = tx
        .prepare_cached(
            "INSERT INTO guidelines (id, scope, name, text, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            id.as_str(),
            p.scope.as_str(),
            p.name.as_str(),
            p.text.as_str(),
            p.enabled,
            at,
            at,
        ]);
    match res {
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => {
            return Err(conflict(format!("guideline '{}' already exists", p.name)));
        }
        Err(e) => return Err(StoreError::from(e).into()),
    }
    load_by_id(tx, &id)?
        .ok_or_else(|| StoreError::decode("guideline", "inserted row missing").into())
}

pub(crate) fn update_guideline_in(
    tx: &Connection,
    p: &UpdateGuideline,
    now: Timestamp,
) -> Result<Guideline, CallError> {
    p.check().map_err(invalid_all)?;
    let at = ns(now)?;
    let res = tx
        .prepare_cached(
            "UPDATE guidelines
             SET scope = ?2, name = ?3, text = ?4, enabled = ?5, updated_at = ?6
             WHERE id = ?1",
        )?
        .execute(params![
            p.id.as_str(),
            p.scope.as_str(),
            p.name.as_str(),
            p.text.as_str(),
            p.enabled,
            at,
        ]);
    let changed = match res {
        Ok(n) => n,
        Err(e) if is_unique_violation(&e) => {
            return Err(conflict(format!("guideline '{}' already exists", p.name)));
        }
        Err(e) => return Err(StoreError::from(e).into()),
    };
    if changed == 0 {
        return Err(not_found(format!("no guideline {}", p.id)));
    }
    load_by_id(tx, &p.id)?
        .ok_or_else(|| StoreError::decode("guideline", "updated row missing").into())
}

impl Store {
    /// `guidelines.list`: all configured guidelines ordered oldest-first then by name.
    pub fn list_guidelines(&self) -> Result<GuidelineList, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM guidelines ORDER BY created_at ASC, name ASC"
        ))?;
        let rows = stmt.query_map([], |row| Ok(read_row(row)))?;
        let guidelines = rows.collect::<Result<Result<Vec<_>, _>, _>>()??;
        Ok(GuidelineList { guidelines })
    }

    /// Enabled guidelines for a specific scope, ordered oldest-first then by name.
    pub fn enabled_guidelines(&self, scope: GuidelineScope) -> Result<Vec<Guideline>, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM guidelines
             WHERE scope = ?1 AND enabled = 1
             ORDER BY created_at ASC, name ASC"
        ))?;
        let rows = stmt.query_map([scope.as_str()], |row| Ok(read_row(row)))?;
        rows.collect::<Result<Result<Vec<_>, _>, _>>()?
    }

    /// `guidelines.get`: one guideline by id, or `not_found`.
    pub fn get_guideline(&self, id: &GuidelineId) -> Result<Guideline, CallError> {
        load_by_id(&self.conn, id)?.ok_or_else(|| not_found(format!("no guideline {id}")))
    }

    /// `guidelines.create`: validates fields, enforces [`MAX_GUIDELINES`] and unique `(scope, name)`.
    pub fn create_guideline(
        &mut self,
        p: &CreateGuideline,
        now: Timestamp,
    ) -> Result<Guideline, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let created = insert_guideline_in(&tx, p, now)?;
        tx.commit()?;
        Ok(created)
    }

    /// `guidelines.update`: validates fields, checks existence and unique `(scope, name)`.
    pub fn update_guideline(
        &mut self,
        p: &UpdateGuideline,
        now: Timestamp,
    ) -> Result<Guideline, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = update_guideline_in(&tx, p, now)?;
        tx.commit()?;
        Ok(updated)
    }

    /// `guidelines.delete`: removes a guideline by id, or `not_found`.
    pub fn delete_guideline(&mut self, id: &GuidelineId) -> Result<(), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx
            .prepare_cached("DELETE FROM guidelines WHERE id = ?1")?
            .execute([id.as_str()])?;
        if changed == 0 {
            return Err(not_found(format!("no guideline {id}")));
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::Timestamp;
    use armageddon_proto::local_api::ApiErrorCode;
    use armageddon_proto::local_api::guidelines::{
        CreateGuideline, GuidelineScope, MAX_GUIDELINES, UpdateGuideline,
    };

    use super::*;
    use crate::store::Store;

    fn ts(hm: &str) -> Timestamp {
        format!("2026-12-15T{hm}:00Z").parse().unwrap()
    }

    fn create_req(scope: GuidelineScope, name: &str, enabled: bool) -> CreateGuideline {
        CreateGuideline {
            scope,
            name: name.into(),
            text: "Don't review more than 1 MR in each subagent.".into(),
            enabled,
        }
    }

    #[test]
    fn guidelines_crud_and_scope_filtering() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(store.list_guidelines().unwrap().guidelines.is_empty());

        let g1 = store
            .create_guideline(
                &create_req(GuidelineScope::General, "One MR per subagent", true),
                ts("10:00"),
            )
            .unwrap();
        assert!(g1.id.as_str().starts_with("gl_"));
        assert_eq!(store.get_guideline(&g1.id).unwrap(), g1);

        let g2 = store
            .create_guideline(
                &create_req(GuidelineScope::Categorizer, "Group tickets", true),
                ts("10:01"),
            )
            .unwrap();
        let g3 = store
            .create_guideline(
                &create_req(GuidelineScope::General, "Disabled note", false),
                ts("10:02"),
            )
            .unwrap();

        assert_eq!(
            store.list_guidelines().unwrap().guidelines,
            vec![g1.clone(), g2.clone(), g3.clone()]
        );
        assert_eq!(
            store.enabled_guidelines(GuidelineScope::General).unwrap(),
            vec![g1.clone()]
        );
        assert_eq!(
            store
                .enabled_guidelines(GuidelineScope::Categorizer)
                .unwrap(),
            vec![g2.clone()]
        );

        let updated = store
            .update_guideline(
                &UpdateGuideline {
                    id: g3.id.clone(),
                    scope: GuidelineScope::Categorizer,
                    name: "Active routing note".into(),
                    text: "Updated text".into(),
                    enabled: true,
                },
                ts("10:05"),
            )
            .unwrap();
        assert_eq!(updated.scope, GuidelineScope::Categorizer);
        assert!(updated.enabled);
        assert_eq!(
            store
                .enabled_guidelines(GuidelineScope::Categorizer)
                .unwrap()
                .len(),
            2
        );

        store.delete_guideline(&g1.id).unwrap();
        assert!(matches!(
            store.get_guideline(&g1.id).unwrap_err(),
            CallError::Refused(e) if e.code == ApiErrorCode::NotFound
        ));
    }

    #[test]
    fn guidelines_validation_duplicate_name_per_scope_and_cap() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(matches!(
            store
                .create_guideline(&create_req(GuidelineScope::General, "   ", true), ts("10:00"))
                .unwrap_err(),
            CallError::Refused(e) if e.code == ApiErrorCode::InvalidParams
        ));
        store
            .create_guideline(
                &create_req(GuidelineScope::General, "Same Name", true),
                ts("10:00"),
            )
            .unwrap();
        // Same name in the same scope is a conflict.
        assert!(matches!(
            store
                .create_guideline(
                    &create_req(GuidelineScope::General, "Same Name", true),
                    ts("10:01")
                )
                .unwrap_err(),
            CallError::Refused(e) if e.code == ApiErrorCode::Conflict
        ));
        // Same name in the other scope is allowed.
        store
            .create_guideline(
                &create_req(GuidelineScope::Categorizer, "Same Name", true),
                ts("10:02"),
            )
            .unwrap();
        for i in 2..MAX_GUIDELINES {
            store
                .create_guideline(
                    &create_req(GuidelineScope::General, &format!("Guideline {i}"), true),
                    ts("10:04"),
                )
                .unwrap();
        }
        assert!(matches!(
            store
                .create_guideline(
                    &create_req(GuidelineScope::General, "One too many", true),
                    ts("10:05")
                )
                .unwrap_err(),
            CallError::Refused(e) if e.code == ApiErrorCode::Conflict
        ));
    }

    #[test]
    fn migration_v5_to_v6_migrates_playbooks_and_categorizer_notes_and_drops_obsolete_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v5.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            conn.pragma_update(None, "application_id", crate::store::schema::APPLICATION_ID)
                .unwrap();
            for (i, sql) in crate::store::schema::MIGRATIONS[..5].iter().enumerate() {
                conn.execute_batch(sql).unwrap();
                conn.pragma_update(None, "user_version", (i + 1) as i64)
                    .unwrap();
            }
            conn.execute(
                "INSERT INTO playbooks (id, name, enabled, prompt, autonomy, created_at, updated_at)
                 VALUES ('pb_01JFM000000000000000000001', 'One MR per subagent', 1,
                         'Never review more than 1 MR in one subagent.', 'propose_only', 100, 200)",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE agent_settings SET categorizer_notes = 'Ignore CI bot spam.' WHERE singleton = 1",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                 VALUES ('ws_01JFM000000000000000000001', 'Checkout', 'doing', 100, 100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO proposals
                   (id, workstream_id, playbook_id, origin, created_at, suggestion,
                    state, state_name, state_at, needs_you)
                 VALUES
                   ('prop_01JFM000000000000000000001', 'ws_01JFM000000000000000000001',
                    'pb_01JFM000000000000000000001', 'playbook', 100,
                    '{\"suggestion\":\"workstream.archive\",\"reason\":\"done\"}',
                    '{\"state\":\"hidden\",\"rule\":{\"id\":\"rule_01JFM000000000000000000001\",\"name\":\"x\"}}',
                    'hidden', 100, 0),
                   ('prop_01JFM000000000000000000002', 'ws_01JFM000000000000000000001',
                    NULL, 'system', 101,
                    '{\"suggestion\":\"rule.add\",\"name\":\"x\",\"dismissed\":5,\"since\":\"2026-12-15T00:00:00Z\"}',
                    '{\"state\":\"pending\"}',
                    'pending', 101, 1)",
                [],
            )
            .unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), 6);

        let general = store.enabled_guidelines(GuidelineScope::General).unwrap();
        assert_eq!(general.len(), 1);
        assert_eq!(general[0].id.as_str(), "gl_01JFM000000000000000000001");
        assert_eq!(general[0].name, "One MR per subagent");
        assert_eq!(
            general[0].text,
            "Never review more than 1 MR in one subagent."
        );

        let cat = store
            .enabled_guidelines(GuidelineScope::Categorizer)
            .unwrap();
        assert_eq!(cat.len(), 1);
        assert_eq!(cat[0].text, "Ignore CI bot spam.");

        // Obsolete rule.add suggestion was pruned, while hidden proposal became dismissed with proactive origin.
        let p1 = store
            .proposal(&armageddon_proto::local_api::proposals::GetProposal {
                id: "prop_01JFM000000000000000000001".parse().unwrap(),
            })
            .unwrap();
        assert_eq!(
            p1.brief.origin,
            armageddon_proto::local_api::proposals::ProposalOrigin::Proactive
        );
        assert_eq!(
            p1.brief.state.name(),
            armageddon_proto::local_api::StateName::Dismissed
        );
        assert!(
            store
                .proposal(&armageddon_proto::local_api::proposals::GetProposal {
                    id: "prop_01JFM000000000000000000002".parse().unwrap(),
                })
                .is_err()
        );

        // Obsolete tables are gone.
        for dropped in [
            "playbooks",
            "playbook_runs",
            "rules",
            "rule_versions",
            "memories",
            "memory_versions",
            "agent_rule_hides",
            "finding_dismissals",
        ] {
            let exists: bool = store
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                    [dropped],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!exists, "table {dropped} should be dropped in V6");
        }
    }
}
