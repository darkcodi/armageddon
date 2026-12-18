//! The person's rules and memories (V49), as proto's `local_api::rules` says the store keeps
//! them: the book alone. Applying the rules, and learning them, come with M9's next items.
//!
//! - A row is the current version. Its versions are written from it by trigger, so history is
//!   always what was shown. Each write makes the next version, or none when it would change
//!   nothing: turning on a rule that is on, or an edit to what it already says.
//! - A write names the version it was made on: any other is `conflict`. An unknown id is
//!   `not_found`, and so is a removed one, except to its undo and its history.
//! - Undo restores the version before the current one, as the next version (`undone`).
//!   Undoing a removal brings the rule or memory back, when there is room for it.
//! - At most [`MAX_RULES`] rules and [`MAX_MEMORIES`] memories aren't removed.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::RuleTitle;
use armageddon_proto::local_api::rules::FindingCategory;
use armageddon_proto::local_api::rules::{
    AddMemory, AddRule, Change, EditMemory, EditRule, GetMemoryHistory, GetRuleHistory,
    MAX_HISTORY, MAX_MEMORIES, MAX_RULES, Memory, MemoryHistory, MemoryOrigin, MemoryVersion,
    NewRule, RemoveMemory, RemoveRule, Rule, RuleBook, RuleHistory, RuleOrigin, RulePart,
    RuleVersion, SetRuleEnabled, UndoMemory, UndoRule,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, ProposalId, RuleId};
use armageddon_proto::{ActionKind, BridgeId};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::proposals::{invalid_all, reeval};
use super::time::from_ns;
use super::{CallError, Store, StoreError, now_ns};
use crate::effects::Executed;

const RULE: &str = "SELECT seq, id, version, name, does, origin, enabled, removed, applied,
 updated_at FROM rules";
const MEMORY: &str = "SELECT seq, id, version, text, origin, removed, updated_at FROM memories";

/// What a rule says, the part each version holds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RuleSays {
    name: String,
    does: RulePart,
    enabled: bool,
    removed: bool,
}

/// What a memory says, the part each version holds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MemorySays {
    text: String,
    removed: bool,
}

struct RuleRow {
    seq: i64,
    id: String,
    version: u32,
    says: RuleSays,
    origin: RuleOrigin,
    applied: u32,
    updated_at: i64,
}

impl RuleRow {
    fn read(r: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let (seq, id, version, name): (i64, String, i64, String) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let (does, origin): (String, String) = (r.get(4)?, r.get(5)?);
        let (enabled, removed, applied, updated_at): (bool, bool, i64, i64) =
            (r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?);
        Ok((|| {
            Ok(Self {
                seq,
                id,
                version: number("rule version", version)?,
                says: RuleSays {
                    name,
                    does: parse("rule part", &does)?,
                    enabled,
                    removed,
                },
                origin: parse("rule origin", &origin)?,
                applied: number("rule applied", applied)?,
                updated_at,
            })
        })())
    }

    fn hit(&self) -> Result<RuleHit, StoreError> {
        Ok(RuleHit {
            seq: self.seq,
            title: RuleTitle {
                id: self
                    .id
                    .as_str()
                    .try_into()
                    .map_err(|e| StoreError::decode("rule id", e))?,
                name: self.says.name.clone(),
            },
        })
    }

    fn rule(self) -> Result<Rule, StoreError> {
        Ok(Rule {
            id: self
                .id
                .as_str()
                .try_into()
                .map_err(|e| StoreError::decode("rule id", e))?,
            name: self.says.name,
            does: self.says.does,
            origin: self.origin,
            enabled: self.says.enabled,
            applied: self.applied,
            version: self.version,
            updated_at: from_ns(self.updated_at),
            removed: self.says.removed,
        })
    }
}

struct MemoryRow {
    seq: i64,
    id: String,
    version: u32,
    says: MemorySays,
    origin: MemoryOrigin,
    updated_at: i64,
}

impl MemoryRow {
    fn read(r: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let (seq, id, version, text, origin): (i64, String, i64, String, String) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let (removed, updated_at): (bool, i64) = (r.get(5)?, r.get(6)?);
        Ok((|| {
            Ok(Self {
                seq,
                id,
                version: number("memory version", version)?,
                says: MemorySays { text, removed },
                origin: parse("memory origin", &origin)?,
                updated_at,
            })
        })())
    }

    fn memory(self) -> Result<Memory, StoreError> {
        Ok(Memory {
            id: self
                .id
                .as_str()
                .try_into()
                .map_err(|e| StoreError::decode("memory id", e))?,
            text: self.says.text,
            origin: self.origin,
            version: self.version,
            updated_at: from_ns(self.updated_at),
            removed: self.says.removed,
        })
    }
}

impl Store {
    /// `rules.list`: every rule and memory that isn't removed, each in the order it was added.
    pub fn rules_book(&self) -> Result<RuleBook, StoreError> {
        let mut rules = Vec::new();
        let mut stmt = self
            .conn
            .prepare_cached(&format!("{RULE} WHERE removed = 0 ORDER BY seq"))?;
        for row in stmt.query_map([], RuleRow::read)? {
            rules.push(row??.rule()?);
        }
        let mut memories = Vec::new();
        let mut stmt = self
            .conn
            .prepare_cached(&format!("{MEMORY} WHERE removed = 0 ORDER BY seq"))?;
        for row in stmt.query_map([], MemoryRow::read)? {
            memories.push(row??.memory()?);
        }
        Ok(RuleBook { rules, memories })
    }

    /// `rules.add`: a rule in your words, at version 1. `invalid_params` at `name` when
    /// [`MAX_RULES`] aren't removed. When added enabled, re-evaluates what's already stored.
    pub fn add_rule(
        &mut self,
        add: &AddRule,
        now: jiff::Timestamp,
    ) -> Result<(Rule, Executed), CallError> {
        add.check().map_err(invalid_all)?;
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if shown_rules(&tx)? >= MAX_RULES {
            return Err(invalid(
                "name",
                format!("There's room for {MAX_RULES} rules. Remove one to add another."),
            ));
        }
        let id = crate::ids::rule_id(now)?;
        tx.prepare_cached(
            "INSERT INTO rules (id, version, name, does, origin, enabled, removed, change,
              updated_at)
             VALUES (?1, 1, ?2, ?3, ?4, ?5, 0, ?6, ?7)",
        )?
        .execute(params![
            id.as_str(),
            add.name,
            json(&add.does)?,
            json(&RuleOrigin::YouSaid {
                at: Timestamp::from(now)
            })?,
            add.enabled,
            json(&Change::Added)?,
            at,
        ])?;
        let mut out = Executed::default();
        if add.enabled {
            let row = rule_now(&tx, id.as_str())?;
            let hit = row.hit()?;
            reeval::on(&tx, &hit, &row.says.does, now, &mut out)?;
        }
        let rule = rule_now(&tx, id.as_str())?;
        tx.commit()?;
        Ok((rule.rule()?, out))
    }

    /// `rules.edit`: new words, a new part, or both, as the next version.
    pub fn edit_rule(
        &mut self,
        edit: &EditRule,
        now: jiff::Timestamp,
    ) -> Result<(Rule, Executed), CallError> {
        edit.check().map_err(invalid_all)?;
        self.next_rule(edit.id.as_str(), edit.version, now, |says| {
            let mut next = says.clone();
            if let Some(name) = &edit.name {
                next.name.clone_from(name);
            }
            if let Some(does) = &edit.does {
                next.does = does.clone();
            }
            Ok((next, Change::Edited))
        })
    }

    /// `rules.set_enabled`: the toggle, as the next version. To what it already is, it answers
    /// the rule as it is. Crossing enabled-ness re-evaluates what's already stored.
    pub fn set_rule_enabled(
        &mut self,
        set: &SetRuleEnabled,
        now: jiff::Timestamp,
    ) -> Result<(Rule, Executed), CallError> {
        self.next_rule(set.id.as_str(), set.version, now, |says| {
            let next = RuleSays {
                enabled: set.enabled,
                ..says.clone()
            };
            let change = if set.enabled {
                Change::Enabled
            } else {
                Change::Disabled
            };
            Ok((next, change))
        })
    }

    /// `rules.remove`: the rule is listed nowhere, and answered with `removed` for its undo.
    /// Removing an enabled rule brings back what it hid.
    pub fn remove_rule(
        &mut self,
        remove: &RemoveRule,
        now: jiff::Timestamp,
    ) -> Result<(Rule, Executed), CallError> {
        self.next_rule(remove.id.as_str(), remove.version, now, |says| {
            let next = RuleSays {
                removed: true,
                ..says.clone()
            };
            Ok((next, Change::Removed))
        })
    }

    /// `rules.undo`: what the version before `version` said, as the next version. A removed
    /// rule's undo brings it back, when there's room. `invalid_params` at `version` at the
    /// first version, and at `id` with no room. Crossing enabled-ness re-evaluates what's
    /// already stored.
    pub fn undo_rule(
        &mut self,
        undo: &UndoRule,
        now: jiff::Timestamp,
    ) -> Result<(Rule, Executed), CallError> {
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = rule_row(&tx, undo.id.as_str())?.ok_or_else(|| not_found("rule"))?;
        on_version(row.version, undo.version, "rule")?;
        let to = earlier(row.version)?;
        let before = tx
            .prepare_cached(
                "SELECT name, does, enabled, removed FROM rule_versions
                 WHERE rule = ?1 AND version = ?2",
            )?
            .query_row(params![row.seq, to], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                ))
            })?;
        let says = RuleSays {
            name: before.0,
            does: parse("rule part", &before.1)?,
            enabled: before.2,
            removed: before.3,
        };
        if row.says.removed && !says.removed && shown_rules(&tx)? >= MAX_RULES {
            return Err(invalid(
                "id",
                format!("There's room for {MAX_RULES} rules. Remove one to bring this back."),
            ));
        }
        let was_live = row.says.enabled && !row.says.removed;
        let is_live = says.enabled && !says.removed;
        write_rule(&tx, &row, &says, &Change::Undone { to }, at)?;
        let mut out = Executed::default();
        if was_live != is_live {
            let written = rule_now(&tx, undo.id.as_str())?;
            let hit = written.hit()?;
            if is_live {
                reeval::on(&tx, &hit, &written.says.does, now, &mut out)?;
            } else {
                reeval::off(&tx, &hit, now, &mut out)?;
            }
        } else if was_live && row.says.does != says.does {
            let written = rule_now(&tx, undo.id.as_str())?;
            let hit = written.hit()?;
            reeval::off(&tx, &hit, now, &mut out)?;
            reeval::on(&tx, &hit, &written.says.does, now, &mut out)?;
        }
        let rule = rule_now(&tx, undo.id.as_str())?;
        tx.commit()?;
        Ok((rule.rule()?, out))
    }

    /// `rules.history`: its versions newest first, at most [`MAX_HISTORY`], and how many more.
    /// A removed rule's too, for its undo.
    pub fn rule_history(&self, get: &GetRuleHistory) -> Result<RuleHistory, CallError> {
        let row = rule_row(&self.conn, get.id.as_str())?.ok_or_else(|| not_found("rule"))?;
        let mut versions = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT version, name, does, enabled, removed, change, at FROM rule_versions
             WHERE rule = ?1 ORDER BY version DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![row.seq, MAX_HISTORY as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        for r in rows {
            let (version, name, does, enabled, removed, change, at) = r?;
            versions.push(RuleVersion {
                version: number("rule version", version)?,
                name,
                does: parse("rule part", &does)?,
                enabled,
                removed,
                change: parse("rule change", &change)?,
                at: from_ns(at),
            });
        }
        let more = row.version.saturating_sub(MAX_HISTORY as u32);
        Ok(RuleHistory { versions, more })
    }

    /// `memories.add`: a fact in your words, at version 1. `invalid_params` at `text` when
    /// [`MAX_MEMORIES`] aren't removed.
    pub fn add_memory(
        &mut self,
        add: &AddMemory,
        now: jiff::Timestamp,
    ) -> Result<Memory, CallError> {
        add.check().map_err(invalid_all)?;
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if shown_memories(&tx)? >= MAX_MEMORIES {
            return Err(invalid(
                "text",
                format!("There's room for {MAX_MEMORIES} memories. Remove one to add another."),
            ));
        }
        let id = crate::ids::memory_id(now)?;
        tx.prepare_cached(
            "INSERT INTO memories (id, version, text, origin, removed, change, updated_at)
             VALUES (?1, 1, ?2, ?3, 0, ?4, ?5)",
        )?
        .execute(params![
            id.as_str(),
            add.text,
            json(&MemoryOrigin::YouSaid {
                at: Timestamp::from(now)
            })?,
            json(&Change::Added)?,
            at,
        ])?;
        let memory = memory_now(&tx, id.as_str())?;
        tx.commit()?;
        Ok(memory.memory()?)
    }

    /// `memories.edit`: new words, as the next version. The words it already has answer the
    /// memory as it is.
    pub fn edit_memory(
        &mut self,
        edit: &EditMemory,
        now: jiff::Timestamp,
    ) -> Result<Memory, CallError> {
        edit.check().map_err(invalid_all)?;
        self.next_memory(edit.id.as_str(), edit.version, now, |says| {
            let next = MemorySays {
                text: edit.text.clone(),
                ..says.clone()
            };
            (next, Change::Edited)
        })
    }

    /// `memories.remove`: the memory is listed nowhere, and answered with `removed` for its
    /// undo.
    pub fn remove_memory(
        &mut self,
        remove: &RemoveMemory,
        now: jiff::Timestamp,
    ) -> Result<Memory, CallError> {
        self.next_memory(remove.id.as_str(), remove.version, now, |says| {
            let next = MemorySays {
                removed: true,
                ..says.clone()
            };
            (next, Change::Removed)
        })
    }

    /// `memories.undo`, as [`Store::undo_rule`].
    pub fn undo_memory(
        &mut self,
        undo: &UndoMemory,
        now: jiff::Timestamp,
    ) -> Result<Memory, CallError> {
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = memory_row(&tx, undo.id.as_str())?.ok_or_else(|| not_found("memory"))?;
        on_version(row.version, undo.version, "memory")?;
        let to = earlier(row.version)?;
        let (text, removed) = tx
            .prepare_cached(
                "SELECT text, removed FROM memory_versions WHERE memory = ?1 AND version = ?2",
            )?
            .query_row(params![row.seq, to], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let says = MemorySays { text, removed };
        if row.says.removed && !says.removed && shown_memories(&tx)? >= MAX_MEMORIES {
            return Err(invalid(
                "id",
                format!("There's room for {MAX_MEMORIES} memories. Remove one to bring this back."),
            ));
        }
        write_memory(&tx, &row, &says, &Change::Undone { to }, at)?;
        let memory = memory_now(&tx, undo.id.as_str())?;
        tx.commit()?;
        Ok(memory.memory()?)
    }

    /// `memories.history`, as [`Store::rule_history`].
    pub fn memory_history(&self, get: &GetMemoryHistory) -> Result<MemoryHistory, CallError> {
        let row = memory_row(&self.conn, get.id.as_str())?.ok_or_else(|| not_found("memory"))?;
        let mut versions = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT version, text, removed, change, at FROM memory_versions
             WHERE memory = ?1 ORDER BY version DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![row.seq, MAX_HISTORY as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for r in rows {
            let (version, text, removed, change, at) = r?;
            versions.push(MemoryVersion {
                version: number("memory version", version)?,
                text,
                removed,
                change: parse("memory change", &change)?,
                at: from_ns(at),
            });
        }
        let more = row.version.saturating_sub(MAX_HISTORY as u32);
        Ok(MemoryHistory { versions, more })
    }

    /// The next version of a rule that isn't removed, as `next` says, on `version`. What
    /// changes nothing answers the rule as it is. Crossing enabled-ness re-evaluates what's
    /// already stored.
    fn next_rule(
        &mut self,
        id: &str,
        version: u32,
        now: jiff::Timestamp,
        next: impl FnOnce(&RuleSays) -> Result<(RuleSays, Change), CallError>,
    ) -> Result<(Rule, Executed), CallError> {
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = rule_row(&tx, id)?
            .filter(|row| !row.says.removed)
            .ok_or_else(|| not_found("rule"))?;
        on_version(row.version, version, "rule")?;
        let (says, change) = next(&row.says)?;
        if says == row.says {
            return Ok((row.rule()?, Executed::default()));
        }
        let was_live = row.says.enabled && !row.says.removed;
        let is_live = says.enabled && !says.removed;
        write_rule(&tx, &row, &says, &change, at)?;
        let mut out = Executed::default();
        if was_live != is_live {
            let written = rule_now(&tx, id)?;
            let hit = written.hit()?;
            if is_live {
                reeval::on(&tx, &hit, &written.says.does, now, &mut out)?;
            } else {
                reeval::off(&tx, &hit, now, &mut out)?;
            }
        } else if was_live && row.says.does != says.does {
            let written = rule_now(&tx, id)?;
            let hit = written.hit()?;
            reeval::off(&tx, &hit, now, &mut out)?;
            reeval::on(&tx, &hit, &written.says.does, now, &mut out)?;
        }
        let rule = rule_now(&tx, id)?;
        tx.commit()?;
        Ok((rule.rule()?, out))
    }

    /// The next version of a memory that isn't removed, as [`Store::next_rule`].
    fn next_memory(
        &mut self,
        id: &str,
        version: u32,
        now: jiff::Timestamp,
        next: impl FnOnce(&MemorySays) -> (MemorySays, Change),
    ) -> Result<Memory, CallError> {
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = memory_row(&tx, id)?
            .filter(|row| !row.says.removed)
            .ok_or_else(|| not_found("memory"))?;
        on_version(row.version, version, "memory")?;
        let (says, change) = next(&row.says);
        if says == row.says {
            return Ok(row.memory()?);
        }
        write_memory(&tx, &row, &says, &change, at)?;
        let memory = memory_now(&tx, id)?;
        tx.commit()?;
        Ok(memory.memory()?)
    }
}

// ---------------------------------------------------------------------------------------------
// Applying (rule 1): which enabled rule covers a proposal, and its count.

/// A rule that covers a proposal: its row, and its title for the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RuleHit {
    pub seq: i64,
    pub title: RuleTitle,
}

impl RuleHit {
    fn read(r: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let (seq, id, name): (i64, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok(RuleId::try_from(id.as_str())
            .map_err(|e| StoreError::decode("rule id", e))
            .map(|id| Self {
                seq,
                title: RuleTitle { id, name },
            }))
    }
}

/// Enabled rules that aren't removed, of one part.
const LIVE: &str = "SELECT seq, id, name FROM rules
 WHERE removed = 0 AND enabled = 1 AND json_extract(does, '$.does') = ?1";

/// The enabled `hide` rule, first added, that hides `finding` in proposals of `kind` from
/// `bridge`. Correctness and security are never hidden, whatever a rule says.
pub(crate) fn hiding(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    finding: &FindingCategory,
) -> Result<Option<RuleHit>, StoreError> {
    if !finding.hideable() {
        return Ok(None);
    }
    let finding = json(finding)?;
    conn.prepare_cached(&format!(
        "{LIVE} AND json_extract(does, '$.kind') = ?2
          AND (json_type(does, '$.bridge') IS NULL OR json_extract(does, '$.bridge') = ?3)
          AND EXISTS (SELECT 1 FROM json_each(does, '$.findings') WHERE json_quote(value) = ?4)
         ORDER BY seq LIMIT 1"
    ))?
    .query_row(
        params!["hide", kind.as_str(), bridge.as_str(), finding],
        RuleHit::read,
    )
    .optional()?
    .transpose()
}

/// The enabled `never` rule, first added, on `target` of `bridge`.
pub(crate) fn never_to(
    conn: &Connection,
    bridge: &BridgeId,
    target: &str,
) -> Result<Option<RuleHit>, StoreError> {
    conn.prepare_cached(&format!(
        "{LIVE} AND json_extract(does, '$.bridge') = ?2 AND json_extract(does, '$.target') = ?3
         ORDER BY seq LIMIT 1"
    ))?
    .query_row(params!["never", bridge.as_str(), target], RuleHit::read)
    .optional()?
    .transpose()
}

/// The enabled `ask` rules on `kind` of `bridge`, each with its scope, first added first.
pub(crate) fn asking(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
) -> Result<Vec<(RuleHit, String)>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, id, name, json_extract(does, '$.scope') FROM rules
         WHERE removed = 0 AND enabled = 1 AND json_extract(does, '$.does') = 'ask'
           AND json_extract(does, '$.bridge') = ?1 AND json_extract(does, '$.kind') = ?2
         ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![bridge.as_str(), kind.as_str()], |r| {
        Ok((RuleHit::read(r)?, r.get::<_, String>(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (hit, scope) = row?;
        out.push((hit?, scope));
    }
    Ok(out)
}

/// One more time `rule` applied ("applied 9 times"), never past what the wire holds.
pub(crate) fn applied(conn: &Connection, rule: &RuleHit) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE rules SET applied = min(applied + 1, 4294967295) WHERE seq = ?1")?
        .execute([rule.seq])?;
    Ok(())
}

/// The rule's id and current title for an Activity item, by its row's `seq`.
pub(crate) fn title_by_seq(conn: &Connection, seq: i64) -> Result<RuleTitle, StoreError> {
    let (id, name): (String, String) = conn
        .prepare_cached("SELECT id, name FROM rules WHERE seq = ?1")?
        .query_row([seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let id = RuleId::try_from(id.as_str()).map_err(|e| StoreError::decode("rule id", e))?;
    Ok(RuleTitle { id, name })
}

/// Inserts a `rule.add` card's [`NewRule`] enabled at version 1 with [`RuleOrigin::Learned`] and
/// [`Change::Accepted`], returning its [`RuleHit`] for immediate re-evaluation. Refuses with
/// `invalid_params` at `id` when the rule no longer checks or [`MAX_RULES`] are already listed.
pub(crate) fn insert_accepted_rule(
    tx: &Connection,
    proposal: &ProposalId,
    dismissed: u32,
    rule: &NewRule,
    now: jiff::Timestamp,
) -> Result<RuleHit, CallError> {
    let mut problems = Vec::new();
    rule.check_at(&mut problems, "");
    if let Some(first) = problems.first() {
        return Err(invalid("id", first.message.clone()));
    }
    if shown_rules(tx)? >= MAX_RULES {
        return Err(invalid(
            "id",
            format!("There's room for {MAX_RULES} rules. Remove one to add another."),
        ));
    }
    let at = now_ns(now)?;
    let id = crate::ids::rule_id(now)?;
    tx.prepare_cached(
        "INSERT INTO rules (id, version, name, does, origin, enabled, removed, change,
          updated_at)
         VALUES (?1, 1, ?2, ?3, ?4, 1, 0, ?5, ?6)",
    )?
    .execute(params![
        id.as_str(),
        rule.name,
        json(&rule.does)?,
        json(&RuleOrigin::Learned {
            proposal: proposal.clone(),
            dismissed,
        })?,
        json(&Change::Accepted {
            proposal: proposal.clone(),
        })?,
        at,
    ])?;
    let row = rule_now(tx, id.as_str())?;
    Ok(row.hit()?)
}

fn write_rule(
    conn: &Connection,
    row: &RuleRow,
    says: &RuleSays,
    change: &Change,
    at: i64,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE rules SET version = version + 1, name = ?2, does = ?3, enabled = ?4,
          removed = ?5, change = ?6, updated_at = ?7
         WHERE seq = ?1",
    )?
    .execute(params![
        row.seq,
        says.name,
        json(&says.does)?,
        says.enabled,
        says.removed,
        json(change)?,
        at,
    ])?;
    Ok(())
}

fn write_memory(
    conn: &Connection,
    row: &MemoryRow,
    says: &MemorySays,
    change: &Change,
    at: i64,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE memories SET version = version + 1, text = ?2, removed = ?3, change = ?4,
          updated_at = ?5
         WHERE seq = ?1",
    )?
    .execute(params![row.seq, says.text, says.removed, json(change)?, at])?;
    Ok(())
}

fn rule_row(conn: &Connection, id: &str) -> Result<Option<RuleRow>, StoreError> {
    conn.prepare_cached(&format!("{RULE} WHERE id = ?1"))?
        .query_row([id], RuleRow::read)
        .optional()?
        .transpose()
}

/// A row this transaction just wrote.
fn rule_now(conn: &Connection, id: &str) -> Result<RuleRow, StoreError> {
    conn.prepare_cached(&format!("{RULE} WHERE id = ?1"))?
        .query_row([id], RuleRow::read)?
}

/// A row this transaction just wrote.
fn memory_now(conn: &Connection, id: &str) -> Result<MemoryRow, StoreError> {
    conn.prepare_cached(&format!("{MEMORY} WHERE id = ?1"))?
        .query_row([id], MemoryRow::read)?
}

fn memory_row(conn: &Connection, id: &str) -> Result<Option<MemoryRow>, StoreError> {
    conn.prepare_cached(&format!("{MEMORY} WHERE id = ?1"))?
        .query_row([id], MemoryRow::read)
        .optional()?
        .transpose()
}

fn shown_rules(conn: &Connection) -> Result<usize, StoreError> {
    let n: i64 = conn
        .prepare_cached("SELECT count(*) FROM rules WHERE removed = 0")?
        .query_row([], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

fn shown_memories(conn: &Connection) -> Result<usize, StoreError> {
    let n: i64 = conn
        .prepare_cached("SELECT count(*) FROM memories WHERE removed = 0")?
        .query_row([], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// `conflict` unless the write was made on the current version.
fn on_version(current: u32, named: u32, what: &str) -> Result<(), CallError> {
    if current == named {
        Ok(())
    } else {
        Err(CallError::Refused(ApiError::new(
            ApiErrorCode::Conflict,
            format!("The {what} changed since you saw it."),
        )))
    }
}

/// The version an undo of `current` restores.
fn earlier(current: u32) -> Result<u32, CallError> {
    match current.checked_sub(1) {
        Some(to) if to >= 1 => Ok(to),
        _ => Err(invalid(
            "version",
            "There's no earlier version to go back to.",
        )),
    }
}

fn invalid(path: &str, message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::invalid_params(Some(path.to_owned()), message))
}

fn not_found(what: &str) -> CallError {
    CallError::Refused(ApiError::new(
        ApiErrorCode::NotFound,
        format!("No such {what}."),
    ))
}

fn json(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::decode("rule book", e))
}

fn parse<T: DeserializeOwned>(what: &'static str, text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::decode(what, e))
}

fn number(what: &'static str, n: i64) -> Result<u32, StoreError> {
    u32::try_from(n).map_err(|e| StoreError::decode(what, e))
}

/// Enabled `guide` rules and non-removed memories for a drafter run, each in the order added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrafterGuidance {
    /// Matching enabled `guide` rules, each as `(id, text)`.
    pub rules: Vec<(RuleId, String)>,
    /// Non-removed memories.
    pub memories: Vec<String>,
}

impl Store {
    /// Enabled `guide` rules whose bridge/kind cover `(bridge, kind)` (all-drafts, bridge-scoped,
    /// kind-scoped, or both) and every non-removed memory, each in the order added.
    pub fn drafter_guidance(
        &self,
        bridge: &BridgeId,
        kind: &ActionKind,
    ) -> Result<DrafterGuidance, StoreError> {
        let mut rules = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name FROM rules
             WHERE removed = 0 AND enabled = 1 AND json_extract(does, '$.does') = 'guide'
               AND (json_extract(does, '$.bridge') IS NULL OR json_extract(does, '$.bridge') = ?1)
               AND (json_extract(does, '$.kind') IS NULL OR json_extract(does, '$.kind') = ?2)
             ORDER BY seq",
        )?;
        for row in stmt.query_map(params![bridge.as_str(), kind.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, name) = row?;
            let id = RuleId::try_from(id.as_str()).map_err(|e| StoreError::decode("rule id", e))?;
            rules.push((id, name));
        }
        let mut memories = Vec::new();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT text FROM memories WHERE removed = 0 ORDER BY seq")?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            memories.push(row?);
        }
        Ok(DrafterGuidance { rules, memories })
    }
}

/// One more time each named rule applied (e.g. a `guide` rule given to a started draft),
/// deduplicated, never lowering `applied` and never past `u32::MAX`.
pub(crate) fn applied_by_ids(conn: &Connection, ids: &[RuleId]) -> Result<(), StoreError> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut stmt = conn
        .prepare_cached("UPDATE rules SET applied = min(applied + 1, 4294967295) WHERE id = ?1")?;
    for id in ids {
        if seen.insert(id.as_str()) {
            stmt.execute([id.as_str()])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
