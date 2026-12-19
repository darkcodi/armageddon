//! Registered bridges (SPEC §7.1): who they are and how they run. Their secrets are in the
//! keyring, never here ([`crate::secrets`]).

pub(super) mod keyring;

use armageddon_proto::local_api::BuiltinBridge;
use armageddon_proto::{BridgeId, LoopbackUrl, Timestamp};
use rusqlite::{Connection, TransactionBehavior, params};

use super::time::{from_ns, to_ns};
use super::{Store, StoreError};
use crate::effects::Executed;

/// A bridge as registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub id: BridgeId,
    /// The display name.
    pub name: String,
    pub created_at: Timestamp,
    pub enabled: bool,
    /// Its removal has begun and must be finished, never undone.
    pub removing: bool,
    pub mode: Mode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The daemon starts it (SPEC §7.2).
    Command(CommandSpec),
    /// It runs on its own and pushes to the daemon (SPEC §7.3).
    Url(LoopbackUrl),
    /// A bridge shipped inside Armageddon; the daemon starts its sibling `armctl bridge run`.
    Builtin(BuiltinBridge),
}

impl Mode {
    /// Whether the daemon supervises the bridge's process (command or built-in).
    pub fn is_managed(&self) -> bool {
        matches!(self, Self::Command(_) | Self::Builtin(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// As the person entered it (`gitlab-bridge`, `~/bin/confluence-bridge`): what the app
    /// shows and edits.
    pub program: String,
    /// The absolute path `program` resolved to when it was entered: what runs. It isn't
    /// resolved again at start, since the daemon's PATH under systemd or launchd isn't the
    /// shell's.
    pub path: String,
    pub args: Vec<String>,
    /// The working folder as the person entered it (`/srv/x`, `~/wiki`), resolved at each
    /// start; the bridge's state folder when `None`.
    pub cwd: Option<String>,
    /// Its own variables, in order.
    pub env: Vec<EnvVar>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvVar {
    pub name: String,
    pub value: EnvValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvValue {
    Plain(String),
    /// Locked in the app: its value is in the keyring.
    Secret,
}

fn decode<T>(what: &'static str) -> impl Fn(T) -> StoreError
where
    T: std::fmt::Display,
{
    move |e| StoreError::decode(what, e)
}

/// The `mode, program, path, args, cwd, url, builtin` columns of a mode.
type ModeColumns<'a> = (
    &'static str,
    Option<&'a str>,
    Option<&'a str>,
    Option<String>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
);

fn mode_columns(mode: &Mode) -> ModeColumns<'_> {
    match mode {
        Mode::Command(c) => (
            "command",
            Some(c.program.as_str()),
            Some(c.path.as_str()),
            Some(serde_json::Value::from(c.args.clone()).to_string()),
            c.cwd.as_deref(),
            None,
            None,
        ),
        Mode::Url(url) => ("url", None, None, None, None, Some(url.as_str()), None),
        Mode::Builtin(builtin) => (
            "builtin",
            None,
            None,
            None,
            None,
            None,
            Some(builtin.as_str()),
        ),
    }
}

/// Writes a command bridge's variables, in order, after its old ones are deleted.
fn insert_env(tx: &Connection, id: &BridgeId, mode: &Mode) -> Result<(), StoreError> {
    if let Mode::Command(c) = mode {
        for (position, var) in (0i64..).zip(&c.env) {
            let (secret, value) = match &var.value {
                EnvValue::Plain(v) => (false, Some(v.as_str())),
                EnvValue::Secret => (true, None),
            };
            tx.execute(
                "INSERT INTO bridge_env (bridge_id, position, name, secret, value)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id.as_str(), position, var.name, secret, value],
            )?;
        }
    }
    Ok(())
}

fn insert(
    tx: &Connection,
    bridge: &Registration,
    generation: Option<&str>,
) -> Result<(), StoreError> {
    let created_at = to_ns(bridge.created_at).ok_or(StoreError::Clock(bridge.created_at))?;
    let (mode, program, path, args, cwd, url, builtin) = mode_columns(&bridge.mode);
    tx.execute(
        "INSERT INTO bridges
               (bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd,
                url, builtin, watched_since, keyring_generation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?3, ?13)",
        params![
            bridge.id.as_str(),
            bridge.name,
            created_at,
            bridge.enabled,
            bridge.removing,
            mode,
            program,
            path,
            args,
            cwd,
            url,
            builtin,
            generation
        ],
    )?;
    insert_env(tx, &bridge.id, &bridge.mode)
}

/// Keep the sender for comparison only. All readers of hellos (including
/// restart, proposals and autonomy) now see no current declaration.
fn require_hello(tx: &Connection, id: &BridgeId) -> Result<(), StoreError> {
    tx.prepare_cached(
        "INSERT INTO awaiting_hello (bridge_id, system, account)
         SELECT bridge_id, json_extract(hello, '$.system'), json_extract(hello, '$.account.id')
         FROM hellos WHERE bridge_id = ?1",
    )?
    .execute([id.as_str()])?;
    tx.prepare_cached("DELETE FROM hellos WHERE bridge_id = ?1")?
        .execute([id.as_str()])?;
    Ok(())
}

fn update(tx: &Connection, id: &BridgeId, name: &str, mode: &Mode) -> Result<bool, StoreError> {
    // Compare the complete command, including its ordered environment.
    // A label change alone leaves the current declaration valid.
    {
        let mut stmt = tx.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM bridges WHERE bridge_id = ?1"
        ))?;
        let mut rows = stmt.query([id.as_str()])?;
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if registration(tx, row)?.mode != *mode {
            require_hello(tx, id)?;
        }
    }
    let (kind, program, path, args, cwd, url, builtin) = mode_columns(mode);
    let changed = tx.execute(
        "UPDATE bridges
             SET name = ?2, mode = ?3, program = ?4, path = ?5, args = ?6, cwd = ?7, url = ?8,
                 builtin = ?9
             WHERE bridge_id = ?1",
        params![
            id.as_str(),
            name,
            kind,
            program,
            path,
            args,
            cwd,
            url,
            builtin
        ],
    )?;
    if changed != 1 {
        return Ok(false);
    }
    tx.execute("DELETE FROM bridge_env WHERE bridge_id = ?1", [id.as_str()])?;
    insert_env(tx, id, mode)?;
    Ok(true)
}

const COLUMNS: &str =
    "bridge_id, name, created_at, enabled, removing, mode, program, path, args, cwd, url, builtin";

fn registration(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<Registration, StoreError> {
    let id: String = row.get(0)?;
    let id = BridgeId::try_from(id).map_err(decode("bridge id"))?;
    let mode: String = row.get(5)?;
    let mode = match mode.as_str() {
        "command" => {
            let args: Option<String> = row.get(8)?;
            let args: Vec<String> = serde_json::from_str(args.as_deref().unwrap_or("[]"))
                .map_err(decode("arguments"))?;
            let program: Option<String> = row.get(6)?;
            let path: Option<String> = row.get(7)?;
            Mode::Command(CommandSpec {
                program: program.unwrap_or_default(),
                path: path.unwrap_or_default(),
                args,
                cwd: row.get(9)?,
                env: env(conn, &id)?,
            })
        }
        "builtin" => {
            let builtin: Option<String> = row.get(11)?;
            Mode::Builtin(
                builtin
                    .unwrap_or_default()
                    .parse::<BuiltinBridge>()
                    .map_err(decode("builtin"))?,
            )
        }
        _ => {
            let url: Option<String> = row.get(10)?;
            Mode::Url(LoopbackUrl::try_from(url.unwrap_or_default()).map_err(decode("url"))?)
        }
    };
    Ok(Registration {
        id,
        name: row.get(1)?,
        created_at: from_ns(row.get(2)?),
        enabled: row.get(3)?,
        removing: row.get(4)?,
        mode,
    })
}

impl Store {
    /// Adds a legacy registration. Fails if its id is taken or its legacy
    /// item is awaiting deletion. New credentials use [`Store::activate_keyring`].
    pub fn insert_bridge(&mut self, bridge: &Registration) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert(&tx, bridge, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Changes a bridge's name and how it runs, its variables replaced in one go; its id,
    /// creation time, enabled and removing stay. `false` when there is no such bridge.
    pub fn update_bridge(
        &mut self,
        id: &BridgeId,
        name: &str,
        mode: &Mode,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = update(&tx, id, name, mode)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Every registration, by id.
    pub fn bridges(&self) -> Result<Vec<Registration>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM bridges ORDER BY bridge_id"))?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(registration(&self.conn, row)?);
        }
        Ok(out)
    }

    /// Sets whether the bridge runs; `None` when there is no such bridge. Turned off, it is no
    /// longer watched: its open lapses end, unwatched. Turned on from off, it is watched from
    /// `now` (`watched_since`): each scope's grace counts from then at the earliest, so none is
    /// stale at the turn-on for the days it was off. Each of its scopes' health is kept again;
    /// one whose lapse row can't be read is skipped, named in [`Executed::unread`], and the
    /// turn-on stands.
    pub fn set_bridge_enabled(
        &mut self,
        id: &BridgeId,
        enabled: bool,
        now: jiff::Timestamp,
    ) -> Result<Option<Executed>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Only a turn from off to on is the person's turn-on: watched from now.
        let changed = tx.execute(
            "UPDATE bridges SET enabled = ?2,
               watched_since = CASE WHEN ?2 = 1 AND enabled = 0 THEN ?3 ELSE watched_since END
             WHERE bridge_id = ?1",
            params![id.as_str(), enabled, super::now_ns(now)?],
        )?;
        if changed != 1 {
            return Ok(None);
        }
        let mut out = Executed::default();
        if enabled {
            super::briefings::open_watches(&tx, id)?;
            super::lapses::turned_on(&tx, id, now, &mut out)?;
        } else {
            super::briefings::close_watches(&tx, id, None, super::now_ns(now)?)?;
            super::lapses::close_bridge(&tx, id, now, &mut out)?;
        }
        super::agents::commitments::marks(&tx, now, &mut out)?;
        tx.commit()?;
        Ok(Some(out))
    }

    /// Marks the bridge as being removed: from now on it is never mapped or started again.
    /// `false` when there is no such bridge.
    pub fn mark_bridge_removing(&mut self, id: &BridgeId) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE bridges SET removing = 1 WHERE bridge_id = ?1",
            params![id.as_str()],
        )?;
        Ok(changed == 1)
    }

    /// Ends a registration that was inserted marked `removing`, once its keyring item is
    /// written: a registration cut short before this is finished as a removal at the next
    /// start, keyring item included. `false` when there is no such bridge.
    pub fn complete_registration(&mut self, id: &BridgeId) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE bridges SET removing = 0 WHERE bridge_id = ?1",
            params![id.as_str()],
        )?;
        Ok(changed == 1)
    }

    /// Permanently marks its action proposals, including decided cards and sends in flight.
    /// Deletes the bridge's registration, its hello, its scopes, and its autonomy levels and
    /// overrides, so a bridge added again under the id starts at *Ask*. Its events and scan
    /// reports stay; with no declared scopes, its coverage is archived. Each of its proposals
    /// that can't be sent any more is withdrawn: a countdown in `changed`, any other waiting one
    /// in `withdrawn`, and a send nothing may have reached, its action stopped; what may have
    /// reached it keeps its state (I3). A suggestion to finish setting it up, if undecided, is
    /// withdrawn: `withdrawn`. Its open lapses end, unwatched: `activity`.
    pub fn forget_bridge(
        &mut self,
        id: &BridgeId,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        super::briefings::close_watches(&tx, id, None, super::now_ns(now)?)?;
        forget_what_waits(&tx, id, now, &mut out)?;
        super::pins::rest_bridge(&tx, id, now, &mut out)?;
        super::pins::rest_oncall_bridge(&tx, id, now, &mut out)?;
        for table in ["bridges", "hellos", "scopes"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE bridge_id = ?1"),
                [id.as_str()],
            )?;
        }
        super::agents::commitments::marks(&tx, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// What [`Store::forget_bridge`] withdraws and ends, for each bridge that has proposals but
    /// no registration any more: one removed before its proposals were withdrawn with it. Run
    /// at start. Also withdraws old waiting cards identified at upgrade, even if
    /// their bridge id is registered again. A second run finds nothing to do.
    pub fn withdraw_orphans(&mut self, now: jiff::Timestamp) -> Result<Executed, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        for id in super::proposals::orphans(&tx)? {
            forget_what_waits(&tx, &id, now, &mut out)?;
        }
        super::proposals::withdraw_marked(&tx, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// The daemon heard from `bridge` at `at`. The time only moves forward: an earlier one
    /// changes nothing, and so does a bridge not registered.
    pub fn set_heard(&mut self, bridge: &BridgeId, at: Timestamp) -> Result<(), StoreError> {
        self.conn
            .prepare_cached(
                "UPDATE bridges SET last_heard_at = max(coalesce(last_heard_at, 0), ?2)
                 WHERE bridge_id = ?1",
            )?
            .execute(params![
                bridge.as_str(),
                to_ns(at).ok_or(StoreError::Clock(at))?
            ])?;
        Ok(())
    }

    /// When the daemon last heard from each bridge, by id: those never heard from are left out.
    pub fn heard(&self) -> Result<Vec<(BridgeId, Timestamp)>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT bridge_id, last_heard_at FROM bridges
             WHERE last_heard_at IS NOT NULL ORDER BY bridge_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let id = BridgeId::try_from(id).map_err(decode("bridge id"))?;
            out.push((id, from_ns(row.get(1)?)));
        }
        Ok(out)
    }
}

/// A bridge going: its proposals that can't be sent any more withdrawn, its setup card
/// withdrawn, its lapses ended.
fn forget_what_waits(
    conn: &Connection,
    id: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    super::proposals::forget_actions(conn, id, now, out)?;
    super::proposals::needs_settings(conn, id, false, now, out)?;
    super::lapses::close_bridge(conn, id, now, out)
}

fn env(conn: &Connection, id: &BridgeId) -> Result<Vec<EnvVar>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT name, secret, value FROM bridge_env WHERE bridge_id = ?1 ORDER BY position",
    )?;
    let mut rows = stmt.query([id.as_str()])?;
    let mut vars = Vec::new();
    while let Some(row) = rows.next()? {
        let secret: bool = row.get(1)?;
        let value: Option<String> = row.get(2)?;
        vars.push(EnvVar {
            name: row.get(0)?,
            value: match (secret, value) {
                (false, Some(v)) => EnvValue::Plain(v),
                _ => EnvValue::Secret,
            },
        });
    }
    Ok(vars)
}
