//! Plain-English playbooks and per-playbook run budgets (V58).

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ids::{ModelName, PlaybookId, SessionId};
use armageddon_proto::local_api::playbooks::{
    CreatePlaybook, MAX_PLAYBOOKS, Playbook, PlaybookBudget, PlaybookList, UpdatePlaybook,
    builtin_presets,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::proposals::{invalid_all, not_found};
use super::time::{from_ns, to_ns};
use super::{CallError, Store, StoreError};

/// One hour in nanoseconds, for rolling hourly playbook run limits.
const ONE_HOUR_NS: i64 = 60 * 60 * 1_000_000_000;

/// Result of checking a playbook's rate and concurrency budgets before spawning a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybookBudgetCheck {
    Allowed,
    Blocked { reason: String },
}

const COLUMNS: &str = "id, name, enabled, when_text, do_instructions, model, \
    max_runs_per_hour, max_open_per_subject, per_run_micros, preset, created_at, updated_at";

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

fn read_row(row: &Row<'_>) -> Result<Playbook, StoreError> {
    let id = row
        .get::<_, String>(0)?
        .parse::<PlaybookId>()
        .map_err(|e| StoreError::decode("playbook id", e))?;
    let name: String = row.get(1)?;
    let enabled: bool = row.get(2)?;
    let when: String = row.get(3)?;
    let do_instructions: String = row.get(4)?;
    let model = row
        .get::<_, String>(5)?
        .parse::<ModelName>()
        .map_err(|e| StoreError::decode("playbook model", e))?;
    let max_runs_per_hour = u32::try_from(row.get::<_, i64>(6)?)
        .map_err(|e| StoreError::decode("playbook max_runs_per_hour", e))?;
    let max_open_per_subject = u32::try_from(row.get::<_, i64>(7)?)
        .map_err(|e| StoreError::decode("playbook max_open_per_subject", e))?;
    let per_run_micros = row
        .get::<_, Option<i64>>(8)?
        .map(|v| u64::try_from(v).map_err(|e| StoreError::decode("playbook per_run_micros", e)))
        .transpose()?;
    let preset: Option<String> = row.get(9)?;
    let created_at = from_ns(row.get(10)?);
    let updated_at = from_ns(row.get(11)?);
    Ok(Playbook {
        id,
        name,
        enabled,
        when,
        do_instructions,
        model,
        budget: PlaybookBudget {
            max_runs_per_hour,
            max_open_per_subject,
            per_run_micros,
        },
        preset,
        created_at,
        updated_at,
    })
}

fn load_by_id(conn: &Connection, id: &PlaybookId) -> Result<Option<Playbook>, StoreError> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM playbooks WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(read_row(row)))
        .optional()?
        .transpose()
}

fn micros_col(value: Option<u64>) -> Result<Option<i64>, StoreError> {
    value
        .map(|v| i64::try_from(v).map_err(|e| StoreError::decode("playbook per_run_micros", e)))
        .transpose()
}

impl Store {
    /// `playbooks.list`: all configured playbooks oldest-first, plus the built-in presets.
    pub fn list_playbooks(&self) -> Result<PlaybookList, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM playbooks ORDER BY created_at ASC, name ASC"
        ))?;
        let rows = stmt.query_map([], |row| Ok(read_row(row)))?;
        let playbooks = rows.collect::<Result<Result<Vec<_>, _>, _>>()??;
        Ok(PlaybookList {
            playbooks,
            presets: builtin_presets(),
        })
    }

    /// Enabled playbooks, ordered oldest-first then by name.
    pub fn enabled_playbooks(&self) -> Result<Vec<Playbook>, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM playbooks WHERE enabled = 1 ORDER BY created_at ASC, name ASC"
        ))?;
        let rows = stmt.query_map([], |row| Ok(read_row(row)))?;
        rows.collect::<Result<Result<Vec<_>, _>, _>>()?
    }

    /// `playbooks.get`: one playbook by id, or `not_found`.
    pub fn get_playbook(&self, id: &PlaybookId) -> Result<Playbook, CallError> {
        load_by_id(&self.conn, id)?.ok_or_else(|| not_found(format!("no playbook {id}")))
    }

    /// `playbooks.create`: validates fields, enforces [`MAX_PLAYBOOKS`] and unique name.
    pub fn create_playbook(
        &mut self,
        p: &CreatePlaybook,
        now: Timestamp,
    ) -> Result<Playbook, CallError> {
        p.check().map_err(invalid_all)?;
        let at = ns(now)?;
        let per_run = micros_col(p.budget.per_run_micros)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: i64 = tx.query_row("SELECT count(*) FROM playbooks", [], |r| r.get(0))?;
        if usize::try_from(existing).unwrap_or(usize::MAX) >= MAX_PLAYBOOKS {
            return Err(conflict(format!("at most {MAX_PLAYBOOKS} playbooks")));
        }
        let id = crate::ids::playbook_id(now.as_jiff()).map_err(StoreError::from)?;
        let res = tx
            .prepare_cached(
                "INSERT INTO playbooks
                   (id, name, enabled, when_text, do_instructions, model,
                    max_runs_per_hour, max_open_per_subject, per_run_micros,
                    preset, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?
            .execute(params![
                id.as_str(),
                p.name.as_str(),
                p.enabled,
                p.when.as_str(),
                p.do_instructions.as_str(),
                p.model.as_str(),
                i64::from(p.budget.max_runs_per_hour),
                i64::from(p.budget.max_open_per_subject),
                per_run,
                p.preset.as_deref(),
                at,
                at,
            ]);
        match res {
            Ok(_) => {}
            Err(e) if is_unique_violation(&e) => {
                return Err(conflict(format!("playbook '{}' already exists", p.name)));
            }
            Err(e) => return Err(StoreError::from(e).into()),
        }
        let created = load_by_id(&tx, &id)?
            .ok_or_else(|| StoreError::decode("playbook", "inserted row missing"))?;
        tx.commit()?;
        Ok(created)
    }

    /// `playbooks.update`: validates fields, checks existence and unique name.
    pub fn update_playbook(
        &mut self,
        p: &UpdatePlaybook,
        now: Timestamp,
    ) -> Result<Playbook, CallError> {
        p.check().map_err(invalid_all)?;
        let at = ns(now)?;
        let per_run = micros_col(p.budget.per_run_micros)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let res = tx
            .prepare_cached(
                "UPDATE playbooks
                 SET name = ?2, enabled = ?3, when_text = ?4, do_instructions = ?5,
                     model = ?6, max_runs_per_hour = ?7, max_open_per_subject = ?8,
                     per_run_micros = ?9, updated_at = ?10
                 WHERE id = ?1",
            )?
            .execute(params![
                p.id.as_str(),
                p.name.as_str(),
                p.enabled,
                p.when.as_str(),
                p.do_instructions.as_str(),
                p.model.as_str(),
                i64::from(p.budget.max_runs_per_hour),
                i64::from(p.budget.max_open_per_subject),
                per_run,
                at,
            ]);
        let changed = match res {
            Ok(n) => n,
            Err(e) if is_unique_violation(&e) => {
                return Err(conflict(format!("playbook '{}' already exists", p.name)));
            }
            Err(e) => return Err(StoreError::from(e).into()),
        };
        if changed == 0 {
            return Err(not_found(format!("no playbook {}", p.id)));
        }
        let updated = load_by_id(&tx, &p.id)?
            .ok_or_else(|| StoreError::decode("playbook", "updated row missing"))?;
        tx.commit()?;
        Ok(updated)
    }

    /// `playbooks.delete`: removes a playbook by id, or `not_found`.
    pub fn delete_playbook(&mut self, id: &PlaybookId) -> Result<(), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx
            .prepare_cached("DELETE FROM playbooks WHERE id = ?1")?
            .execute([id.as_str()])?;
        if changed == 0 {
            return Err(not_found(format!("no playbook {id}")));
        }
        tx.commit()?;
        Ok(())
    }

    /// Records that `session_id` was launched for `playbook_id` on `subject_key` at `now`.
    pub fn record_playbook_run(
        &mut self,
        session_id: &SessionId,
        playbook_id: &PlaybookId,
        subject_key: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.prepare_cached(
            "INSERT OR REPLACE INTO playbook_runs (session_id, playbook_id, subject_key, started_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            session_id.as_str(),
            playbook_id.as_str(),
            subject_key,
            ns(now)?,
        ])?;
        tx.commit()?;
        Ok(())
    }

    /// Checks whether `playbook_id` is within its hourly run limit and per-subject open-run cap.
    pub fn check_playbook_budget(
        &self,
        playbook_id: &PlaybookId,
        subject_key: &str,
        now: Timestamp,
    ) -> Result<PlaybookBudgetCheck, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(pb) = load_by_id(&tx, playbook_id)? else {
            return Ok(PlaybookBudgetCheck::Blocked {
                reason: format!("Playbook '{playbook_id}' not found"),
            });
        };
        if !pb.enabled {
            return Ok(PlaybookBudgetCheck::Blocked {
                reason: format!("Playbook '{}' is disabled", pb.name),
            });
        }
        let since = ns(now)?.saturating_sub(ONE_HOUR_NS);
        let hourly: i64 = tx
            .prepare_cached(
                "SELECT count(*) FROM playbook_runs
                 WHERE playbook_id = ?1 AND started_at >= ?2",
            )?
            .query_row(params![playbook_id.as_str(), since], |r| r.get(0))?;
        if hourly >= i64::from(pb.budget.max_runs_per_hour) {
            return Ok(PlaybookBudgetCheck::Blocked {
                reason: format!(
                    "Budget paused '{}': reached {} runs/hour",
                    pb.name, pb.budget.max_runs_per_hour
                ),
            });
        }
        let open: i64 = tx
            .prepare_cached(
                "SELECT count(*)
                 FROM playbook_runs r
                 JOIN agent_sessions s ON s.id = r.session_id
                 WHERE r.playbook_id = ?1
                   AND r.subject_key = ?2
                   AND s.state_name NOT IN ('done', 'stopped', 'failed')",
            )?
            .query_row(params![playbook_id.as_str(), subject_key], |r| r.get(0))?;
        if open >= i64::from(pb.budget.max_open_per_subject) {
            return Ok(PlaybookBudgetCheck::Blocked {
                reason: format!(
                    "Budget paused '{}': already {} open run(s) for this subject",
                    pb.name, pb.budget.max_open_per_subject
                ),
            });
        }
        tx.commit()?;
        Ok(PlaybookBudgetCheck::Allowed)
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::Timestamp;
    use armageddon_proto::local_api::ApiErrorCode;
    use armageddon_proto::local_api::agents::SessionState;
    use armageddon_proto::local_api::ids::{ModelName, PlaybookId, SessionId};
    use armageddon_proto::local_api::playbooks::{
        CreatePlaybook, MAX_PLAYBOOKS, PlaybookBudget, UpdatePlaybook, builtin_presets,
    };
    use armageddon_proto::local_api::proposals::AgentRole;
    use serde_json::json;

    use super::*;
    use crate::store::{MayPropose, SessionRecord, Store};

    fn ts(hm: &str) -> Timestamp {
        format!("2026-12-15T{hm}:00Z").parse().unwrap()
    }

    fn create_req(name: &str, enabled: bool) -> CreatePlaybook {
        CreatePlaybook {
            name: name.into(),
            enabled,
            when: "When a message asks a question".into(),
            do_instructions: "Draft a concise reply".into(),
            model: ModelName::try_from("sonnet").unwrap(),
            budget: PlaybookBudget::default(),
            preset: None,
        }
    }

    fn session(store: &mut Store, n: u32, started: &str) -> SessionId {
        let id = SessionId::try_from(format!("ses_01JFP{n:021}").as_str()).unwrap();
        let queued: SessionState = serde_json::from_value(json!({
            "state": "queued",
            "why": "at_once",
            "since": ts(started)
        }))
        .unwrap();
        let mut rec = SessionRecord {
            id: id.clone(),
            role: AgentRole::Drafter,
            workstream: None,
            thread: None,
            proposes: MayPropose::Any,
            cwd: format!("/runs/{n}"),
            claude: format!("0193f000-0000-7000-8000-{n:012}"),
            model: ModelName::try_from("sonnet").unwrap(),
            state: queued,
            started_at: ts(started),
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            host: "{}".into(),
        };
        store.save_session(&rec, ts(started)).unwrap();
        rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
        rec.running_since = Some(ts(started));
        store.save_session(&rec, ts(started)).unwrap();
        id
    }

    fn finish_session(store: &mut Store, id: &SessionId, ended: &str) {
        let done_state = json!({"state": "done", "summary": "done"}).to_string();
        store
            .connection()
            .execute(
                "UPDATE agent_sessions
                 SET state = ?2, state_name = 'done', ended_at = ?3, running_since = NULL
                 WHERE id = ?1",
                params![id.as_str(), done_state, super::ns(ts(ended)).unwrap()],
            )
            .unwrap();
    }

    #[test]
    fn playbooks_crud_round_trip_and_presets() {
        let mut store = Store::open_in_memory().unwrap();
        let initial = store.list_playbooks().unwrap();
        assert!(initial.playbooks.is_empty());
        assert_eq!(initial.presets, builtin_presets());
        assert!(!initial.presets.is_empty());

        let pb1 = store
            .create_playbook(&create_req("Draft replies", true), ts("10:00"))
            .unwrap();
        assert!(pb1.id.as_str().starts_with("pb_"));
        assert_eq!(pb1.created_at, ts("10:00"));
        assert_eq!(pb1.updated_at, ts("10:00"));
        assert_eq!(store.get_playbook(&pb1.id).unwrap(), pb1);

        let mut req2 = create_req("Paused triage", false);
        req2.budget = PlaybookBudget {
            max_runs_per_hour: 5,
            max_open_per_subject: 2,
            per_run_micros: Some(500_000),
        };
        req2.preset = Some("reply".into());
        let pb2 = store.create_playbook(&req2, ts("10:01")).unwrap();

        let listed = store.list_playbooks().unwrap();
        assert_eq!(listed.playbooks, vec![pb1.clone(), pb2.clone()]);
        assert_eq!(store.enabled_playbooks().unwrap(), vec![pb1.clone()]);

        let updated = store
            .update_playbook(
                &UpdatePlaybook {
                    id: pb2.id.clone(),
                    name: "Active triage".into(),
                    enabled: true,
                    when: "Updated condition".into(),
                    do_instructions: "Updated steps".into(),
                    model: ModelName::try_from("opus").unwrap(),
                    budget: PlaybookBudget {
                        max_runs_per_hour: 4,
                        max_open_per_subject: 1,
                        per_run_micros: None,
                    },
                },
                ts("10:05"),
            )
            .unwrap();
        assert_eq!(updated.created_at, ts("10:01"));
        assert_eq!(updated.updated_at, ts("10:05"));
        assert_eq!(updated.preset.as_deref(), Some("reply"));
        assert_eq!(store.enabled_playbooks().unwrap().len(), 2);

        store.delete_playbook(&pb1.id).unwrap();
        for err in [
            store.get_playbook(&pb1.id).unwrap_err(),
            store.delete_playbook(&pb1.id).unwrap_err(),
            store
                .update_playbook(
                    &UpdatePlaybook {
                        id: pb1.id.clone(),
                        name: "Missing".into(),
                        enabled: true,
                        when: "When".into(),
                        do_instructions: String::new(),
                        model: ModelName::try_from("sonnet").unwrap(),
                        budget: PlaybookBudget::default(),
                    },
                    ts("10:06"),
                )
                .unwrap_err(),
        ] {
            assert!(matches!(
                err,
                CallError::Refused(e) if e.code == ApiErrorCode::NotFound
            ));
        }
    }

    #[test]
    fn playbooks_validation_duplicate_name_and_cap() {
        let mut store = Store::open_in_memory().unwrap();

        // Invalid payload (empty name).
        let bad = store
            .create_playbook(&create_req("   ", true), ts("10:00"))
            .unwrap_err();
        assert!(matches!(
            bad,
            CallError::Refused(e) if e.code == ApiErrorCode::InvalidParams
        ));

        let pb1 = store
            .create_playbook(&create_req("Unique Name", true), ts("10:00"))
            .unwrap();
        let dup = store
            .create_playbook(&create_req("Unique Name", true), ts("10:01"))
            .unwrap_err();
        assert!(matches!(
            dup,
            CallError::Refused(e) if e.code == ApiErrorCode::Conflict
        ));

        let pb2 = store
            .create_playbook(&create_req("Other Name", true), ts("10:02"))
            .unwrap();
        let dup_update = store
            .update_playbook(
                &UpdatePlaybook {
                    id: pb2.id.clone(),
                    name: pb1.name.clone(),
                    enabled: true,
                    when: "When".into(),
                    do_instructions: String::new(),
                    model: ModelName::try_from("sonnet").unwrap(),
                    budget: PlaybookBudget::default(),
                },
                ts("10:03"),
            )
            .unwrap_err();
        assert!(matches!(
            dup_update,
            CallError::Refused(e) if e.code == ApiErrorCode::Conflict
        ));

        // Fill up to MAX_PLAYBOOKS and verify the next creation is refused.
        for i in 2..MAX_PLAYBOOKS {
            store
                .create_playbook(&create_req(&format!("Playbook {i}"), true), ts("10:04"))
                .unwrap();
        }
        let over_cap = store
            .create_playbook(&create_req("One too many", true), ts("10:05"))
            .unwrap_err();
        assert!(matches!(
            over_cap,
            CallError::Refused(e) if e.code == ApiErrorCode::Conflict
        ));
    }

    #[test]
    fn playbook_budget_checks_hourly_and_open_per_subject() {
        let mut store = Store::open_in_memory().unwrap();

        // Missing playbook is blocked.
        let missing = PlaybookId::try_from("pb_01JFP000000000000000000000").unwrap();
        assert!(matches!(
            store
                .check_playbook_budget(&missing, "subj:1", ts("10:00"))
                .unwrap(),
            PlaybookBudgetCheck::Blocked { .. }
        ));

        // Disabled playbook is blocked.
        let disabled = store
            .create_playbook(&create_req("Disabled", false), ts("10:00"))
            .unwrap();
        assert!(matches!(
            store
                .check_playbook_budget(&disabled.id, "subj:1", ts("10:00"))
                .unwrap(),
            PlaybookBudgetCheck::Blocked { .. }
        ));

        // Active playbook with max_runs_per_hour=2, max_open_per_subject=1.
        let mut req = create_req("Responder", true);
        req.budget = PlaybookBudget {
            max_runs_per_hour: 2,
            max_open_per_subject: 1,
            per_run_micros: None,
        };
        let pb = store.create_playbook(&req, ts("09:00")).unwrap();
        assert_eq!(
            store
                .check_playbook_budget(&pb.id, "subj:1", ts("10:00"))
                .unwrap(),
            PlaybookBudgetCheck::Allowed
        );

        let s1 = session(&mut store, 1, "10:00");
        store
            .record_playbook_run(&s1, &pb.id, "subj:1", ts("10:00"))
            .unwrap();

        // Same subject blocked by open-per-subject cap.
        match store
            .check_playbook_budget(&pb.id, "subj:1", ts("10:05"))
            .unwrap()
        {
            PlaybookBudgetCheck::Blocked { reason } => {
                assert!(reason.contains("already 1 open run(s)"), "{reason}");
            }
            PlaybookBudgetCheck::Allowed => panic!("expected open-per-subject block"),
        }

        // Different subject still allowed (1 < 2 runs/hour).
        assert_eq!(
            store
                .check_playbook_budget(&pb.id, "subj:2", ts("10:05"))
                .unwrap(),
            PlaybookBudgetCheck::Allowed
        );

        // Finishing s1 frees the per-subject cap.
        finish_session(&mut store, &s1, "10:06");
        assert_eq!(
            store
                .check_playbook_budget(&pb.id, "subj:1", ts("10:07"))
                .unwrap(),
            PlaybookBudgetCheck::Allowed
        );

        // Second run hits the 2 runs/hour limit.
        let s2 = session(&mut store, 2, "10:10");
        store
            .record_playbook_run(&s2, &pb.id, "subj:1", ts("10:10"))
            .unwrap();
        finish_session(&mut store, &s2, "10:12");
        match store
            .check_playbook_budget(&pb.id, "subj:2", ts("10:20"))
            .unwrap()
        {
            PlaybookBudgetCheck::Blocked { reason } => {
                assert!(reason.contains("reached 2 runs/hour"), "{reason}");
            }
            PlaybookBudgetCheck::Allowed => panic!("expected hourly limit block"),
        }

        // Once 10:00 falls outside the rolling 1h window (at 11:01), only s2 (10:10) counts.
        assert_eq!(
            store
                .check_playbook_budget(&pb.id, "subj:2", ts("11:01"))
                .unwrap(),
            PlaybookBudgetCheck::Allowed
        );
    }
}
