//! A keyring write can outlive its caller. Reserve a fresh user in the database,
//! let the daemon write it outside the transaction, then publish by changing
//! the pointer along with the registration. Never overwrite a live item.
//!
//! A stage holds one place in the cleanup journal. On success that same place
//! holds the superseded user, on failure it holds the abandoned write. Neither
//! cleanup nor a late write can name a future registration's generated user.

use std::collections::BTreeSet;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::autonomy::AutonomyRevision;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{EnvValue, Mode, REGISTRATION, Registration, insert, registration, update};
use crate::secrets;
use crate::store::{Store, StoreError, proposals::autonomy_revision};

#[cfg(test)]
mod tests;

const SLOT: &str = "SELECT keyring_generation FROM bridges WHERE bridge_id = ?1";
const EPOCH: &str = "SELECT keyring_epoch FROM bridges WHERE bridge_id = ?1";
const ALLOCATE: &str = "UPDATE keyring_sequence SET issued = issued + 1, pending = pending + 1
    WHERE singleton = 1 AND pending < 1024 RETURNING issued, hex(randomblob(16))";
const RETIRED: &str = "SELECT seq, bridge_id, generation FROM keyring_journal
    WHERE state = 'retired' AND seq > ?1 ORDER BY seq LIMIT 32";

fn user(id: &BridgeId, generation: Option<&str>) -> String {
    match generation {
        Some(slot) => format!("bridge-key/{slot}"),
        None => secrets::user(id),
    }
}

/// The active user, including while removing. One read on a caller's existing
/// V23 connection. An absent registration has no user, even if old items remain.
pub fn keyring_user(conn: &Connection, id: &BridgeId) -> Result<Option<String>, StoreError> {
    let slot: Option<Option<String>> = conn
        .prepare_cached(SLOT)?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    Ok(slot.map(|slot| user(id, slot.as_deref())))
}

/// One consistent read of the registration, its credential pointer and V22.
/// The private epoch distinguishes even identical remove/re-add cycles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringBasis {
    id: BridgeId,
    registration: Option<Registration>,
    epoch: Option<[u8; 16]>,
    generation: Option<String>,
    revision: AutonomyRevision,
    guarded: bool,
}

impl KeyringBasis {
    pub fn registration(&self) -> Option<&Registration> {
        self.registration.as_ref()
    }

    pub fn user(&self) -> Option<String> {
        self.registration
            .as_ref()
            .map(|_| user(&self.id, self.generation.as_deref()))
    }

    pub fn revision(&self) -> &AutonomyRevision {
        &self.revision
    }

    fn current(&self, conn: &Connection) -> Result<bool, StoreError> {
        if self.registration.as_ref().is_some_and(|r| r.removing) {
            return Ok(false);
        }
        let now = basis(conn, &self.id)?;
        Ok(self.epoch == now.epoch
            && self.generation == now.generation
            && self.registration == now.registration
            && (!self.guarded || self.revision == now.revision))
    }
}

fn basis(conn: &Connection, id: &BridgeId) -> Result<KeyringBasis, StoreError> {
    let mut stmt = conn.prepare_cached(&format!("{REGISTRATION} WHERE bridge_id = ?1"))?;
    let mut rows = stmt.query([id.as_str()])?;
    let registration = rows.next()?.map(|r| registration(conn, r)).transpose()?;
    let epoch = conn
        .prepare_cached(EPOCH)?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    let generation = if registration.is_some() {
        conn.prepare_cached(SLOT)?
            .query_row([id.as_str()], |r| r.get(0))?
    } else {
        None
    };
    Ok(KeyringBasis {
        id: id.clone(),
        registration,
        epoch,
        generation,
        revision: autonomy_revision(conn)?,
        guarded: false,
    })
}

/// Ownership of exactly one write. Keep this with a timed-out blocking call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringStage {
    owner: KeyringBasis,
    seq: i64,
    generation: String,
}

impl KeyringStage {
    pub fn user(&self) -> String {
        user(&self.owner.id, Some(&self.generation))
    }

    /// Claim the stage once, in the transaction that will publish it.
    fn consume(&self, tx: &Connection) -> Result<bool, StoreError> {
        let changed = if self.owner.registration.is_some() {
            tx.execute(
                "UPDATE keyring_journal SET state = 'retired', generation = ?4
                WHERE seq = ?1 AND bridge_id = ?2 AND generation = ?3 AND state = 'staged'",
                params![
                    self.seq,
                    self.owner.id.as_str(),
                    self.generation,
                    self.owner.generation
                ],
            )?
        } else {
            tx.execute(
                "DELETE FROM keyring_journal
                WHERE seq = ?1 AND bridge_id = ?2 AND generation = ?3 AND state = 'staged'",
                params![self.seq, self.owner.id.as_str(), self.generation],
            )?
        };
        Ok(changed == 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyringChange {
    Register(Registration),
    Update {
        name: String,
        mode: Mode,
    },
    Edit {
        revision: AutonomyRevision,
        name: String,
        mode: Mode,
    },
    Rotate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringApplied {
    pub registration: Registration,
    pub user: String,
    pub revision: AutonomyRevision,
}

/// A deletion ticket. Acknowledge only after deleting this exact user or
/// confirming that the keyring already has no such item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredKeyring {
    seq: i64,
    id: BridgeId,
    generation: Option<String>,
}

impl RetiredKeyring {
    pub fn cursor(&self) -> i64 {
        self.seq
    }

    pub fn user(&self) -> String {
        user(&self.id, self.generation.as_deref())
    }
}

fn secrets_in(mode: &Mode) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    if let Mode::Command(command) = mode {
        for var in &command.env {
            if var.value == EnvValue::Secret {
                names.insert(var.name.as_str());
            }
        }
    }
    names
}

impl Store {
    /// Ordinary operations are local to this registration. Changes to an
    /// unrelated bridge during a prompt don't invalidate them.
    pub fn keyring_basis(&self, id: &BridgeId) -> Result<KeyringBasis, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let snapshot = basis(&tx, id)?;
        tx.commit()?;
        Ok(snapshot)
    }

    /// Call before reading any credentials for Edit. Only this basis can
    /// activate an Edit, and only at the supplied revision.
    pub fn guarded_keyring_basis(
        &self,
        id: &BridgeId,
        revision: &AutonomyRevision,
    ) -> Result<Option<KeyringBasis>, StoreError> {
        let mut snapshot = self.keyring_basis(id)?;
        if snapshot.registration.as_ref().is_none_or(|r| r.removing)
            || snapshot.revision != *revision
        {
            return Ok(None);
        }
        snapshot.guarded = true;
        Ok(Some(snapshot))
    }

    /// Commit the reservation before handing its user to a keyring writer.
    pub fn stage_keyring(
        &mut self,
        basis: &KeyringBasis,
    ) -> Result<Option<KeyringStage>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !basis.current(&tx)? {
            return Ok(None);
        }
        let (seq, suffix): (i64, String) = tx
            .query_row(ALLOCATE, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or(StoreError::KeyringFull)?;
        let generation = format!("{seq}-{suffix}");
        tx.execute(
            "INSERT INTO keyring_journal (seq, bridge_id, generation, state)
                    VALUES (?1, ?2, ?3, 'staged')",
            params![seq, basis.id.as_str(), generation],
        )?;
        tx.commit()?;
        Ok(Some(KeyringStage {
            owner: basis.clone(),
            seq,
            generation,
        }))
    }

    /// Publish only after the blocking write succeeded. Omitting a stage
    /// asserts identical credential content, which only the daemon can check.
    /// The store also checks the set of secret names. A refusal leaves the
    /// stage available for abandonment and the previous item authoritative.
    pub fn activate_keyring(
        &mut self,
        basis: &KeyringBasis,
        stage: Option<&KeyringStage>,
        change: KeyringChange,
    ) -> Result<Option<KeyringApplied>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !basis.current(&tx)? || basis.guarded != matches!(change, KeyringChange::Edit { .. }) {
            return Ok(None);
        }
        if let KeyringChange::Edit { revision, .. } = &change
            && *revision != basis.revision
        {
            return Ok(None);
        }
        let rotate = matches!(change, KeyringChange::Rotate);
        let next = match (basis.registration(), change) {
            (None, KeyringChange::Register(r))
                if stage.is_some() && r.id == basis.id && !r.removing =>
            {
                r
            }
            (Some(old), KeyringChange::Rotate) if stage.is_some() => old.clone(),
            (
                Some(old),
                KeyringChange::Update { name, mode } | KeyringChange::Edit { name, mode, .. },
            ) if stage.is_some() || secrets_in(&old.mode) == secrets_in(&mode) => Registration {
                name,
                mode,
                ..old.clone()
            },
            _ => return Ok(None),
        };
        if let Some(stage) = stage
            && (stage.owner != *basis || !stage.consume(&tx)?)
        {
            return Ok(None);
        }
        if basis.registration.is_none() {
            insert(&tx, &next)?;
        } else if !rotate && !update(&tx, &next.id, &next.name, &next.mode)? {
            return Ok(None);
        }
        if let Some(stage) = stage {
            let changed = tx.execute(
                "UPDATE bridges SET keyring_generation = ?2 WHERE bridge_id = ?1",
                params![basis.id.as_str(), stage.generation],
            )?;
            if changed != 1 {
                return Ok(None);
            }
        }
        let applied = KeyringApplied {
            user: user(
                &next.id,
                stage
                    .map(|s| &s.generation)
                    .or(basis.generation.as_ref())
                    .map(String::as_str),
            ),
            registration: next,
            revision: autonomy_revision(&tx)?,
        };
        tx.commit()?;
        Ok(Some(applied))
    }

    /// After a failed write or activation. Wait for a timed-out write to
    /// finish before abandoning it so deletion cannot race that write.
    pub fn abandon_keyring(&mut self, stage: &KeyringStage) -> Result<bool, StoreError> {
        Ok(self.conn.execute(
            "UPDATE keyring_journal SET state = 'retired'
            WHERE seq = ?1 AND bridge_id = ?2 AND generation = ?3 AND state IN ('staged','lost')",
            params![stage.seq, stage.owner.id.as_str(), stage.generation],
        )? == 1)
    }

    /// Exclusive daemon startup only, before accepting any new operations.
    /// No stage from the preceding process can still be published.
    pub fn recover_keyring(&mut self) -> Result<usize, StoreError> {
        Ok(self.conn.execute(
            "UPDATE keyring_journal SET state = 'retired'
            WHERE state IN ('staged','lost')",
            [],
        )?)
    }

    /// Start at zero. A cursor lets the daemon skip temporarily locked items
    /// and retry them on a subsequent pass.
    pub fn retired_keyring(&self, after: i64) -> Result<Vec<RetiredKeyring>, StoreError> {
        let mut stmt = self.conn.prepare_cached(RETIRED)?;
        let mut rows = stmt.query([after])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(1)?;
            items.push(RetiredKeyring {
                seq: row.get(0)?,
                id: BridgeId::try_from(id).map_err(super::decode("bridge id"))?,
                generation: row.get(2)?,
            });
        }
        Ok(items)
    }

    pub fn finish_keyring_cleanup(&mut self, entry: &RetiredKeyring) -> Result<bool, StoreError> {
        Ok(self.conn.execute(
            "DELETE FROM keyring_journal
            WHERE seq = ?1 AND bridge_id = ?2 AND generation IS ?3 AND state = 'retired'",
            params![entry.seq, entry.id.as_str(), entry.generation],
        )? == 1)
    }
}
