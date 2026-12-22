//! The actions' key store (SPEC §9.5, §12.2): every key the bridge took, with its body's hash and
//! its outcome, kept 8 days, so an action runs at most once per key, across restarts too.
//!
//! # On disk
//!
//! `actions/journal`, in [`journal`]'s framing (checksummed records, lengths bounded before
//! anything is allocated). Each record is a JSON object:
//!
//! | Record | Written | Synced |
//! | --- | --- | --- |
//! | `received` | the action passed its checks, before `202`; with the action itself | yes |
//! | `started` | right before `act` is called | yes, before `act` |
//! | `final` | `act` returned, or the action was refused (`push: false`: the `422` was its outcome) | yes |
//! | `settled` | an `unknown` outcome replaced, once, by what the bridge found out (SPEC §12.5) | yes |
//! | `sent` | the outcome is in the outbox | no |
//!
//! # Why an action never runs twice
//!
//! `act` is called only once `started` is on disk, and nothing ever calls it for a key that has
//! a `started` record. At open, each key goes by its last record:
//!
//! | Last record | At open |
//! | --- | --- |
//! | `received` | queued again: `act` was never called |
//! | `started` | final `unknown`, pushed, never run again: `act` may have run |
//! | `final` | that outcome pushed again, byte for byte: it may not have reached the outbox |
//! | `settled` | the settled outcome pushed again, byte for byte, likewise |
//! | `sent` | nothing |
//!
//! So an outcome is never lost, and a key with a `final` is never given another one, but for
//! the one `settled` an `unknown` may have (SPEC §12.5), which is refused unless the outcome is
//! `unknown` and was never settled before. At worst the same outcome goes twice, which the
//! daemon takes as a duplicate.
//!
//! A record damaged in the middle of the journal (not a torn tail: only the disk does that) may
//! have been a `started`. Then no key is run again: each one at `received` becomes `unknown`.
//!
//! # Compaction
//!
//! At open, after the replay above, and then at most once every 24 h when a key is written: the
//! keys kept are written whole to a new journal, which replaces the old one durably. A key goes
//! once it is older than 8 days **and** its outcome reached the outbox (or was the `422`).
//!
//! # Locking
//!
//! One lock covers looking a key up, checking it and appending its record, so two calls with one
//! key record it once.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use armageddon_proto::actions::{ActionOutcome, ActionReply, ActionRequest, ActionStatus};
use armageddon_proto::outcomes::Outcome;
use armageddon_proto::{ErrorCode, ErrorDetail, IdempotencyKey, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use super::fsutil::{ensure_dir, open_append, write_durably};
use super::journal::{self, Stop};
use super::log::Log;
use super::outbox::{Kind, NewItem, Outbox};
use super::points::{CrashPoint, Points};

/// How long a key is kept: SPEC §9.5 asks for 7 days; a day more covers the daemon's last GET.
pub(crate) const KEEP: Duration = Duration::from_secs(8 * 24 * 60 * 60);
/// How often the journal is compacted, at most.
pub(crate) const COMPACT_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

const JOURNAL: &str = "journal";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "r", rename_all = "snake_case")]
enum Record {
    Received {
        key: IdempotencyKey,
        hash: String,
        deadline: Timestamp,
        at: Timestamp,
        /// Until it starts: replay needs it to run the action.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<Box<ActionRequest>>,
    },
    Started {
        key: IdempotencyKey,
    },
    Final {
        key: IdempotencyKey,
        /// The outbox item, `{"type": "action", …}`, as it is pushed.
        outcome: String,
        push: bool,
    },
    /// The outcome that replaced an `unknown`, as it is pushed.
    Settled {
        key: IdempotencyKey,
        outcome: String,
    },
    Sent {
        key: IdempotencyKey,
    },
}

#[derive(Debug)]
struct Key {
    hash: String,
    deadline: Timestamp,
    at: Timestamp,
    action: Option<Box<ActionRequest>>,
    starts: u32,
    outcome: Option<String>,
    push: bool,
    sent: bool,
    /// An `unknown` was replaced: no outcome replaces it again.
    replaced: bool,
}

impl Key {
    /// Whether the outbox has its outcome, or needs none.
    fn settled(&self) -> bool {
        self.outcome.is_some() && (self.sent || !self.push)
    }

    fn reply(&self) -> ActionReply {
        match self.outcome.as_deref().and_then(read_outcome) {
            Some(outcome) => ActionReply::Final {
                outcome: Box::new(outcome),
            },
            None => ActionReply::Pending,
        }
    }
}

fn read_outcome(item: &str) -> Option<ActionOutcome> {
    match serde_json::from_str::<Outcome>(item) {
        Ok(Outcome::Action(outcome)) => Some(outcome),
        _ => None,
    }
}

/// Why [`Ctx::settle`](super::Ctx::settle) refused, or couldn't keep, a settle.
#[derive(Debug, thiserror::Error)]
pub enum SettleError {
    #[error("no action with this key was received")]
    NotFound,
    #[error("the action hasn't finished")]
    NotFinal,
    #[error("its outcome isn't unknown: only an unknown outcome is settled")]
    NotUnknown,
    #[error("its unknown outcome was settled already")]
    AlreadySettled,
    #[error("an unknown outcome is settled only as succeeded or failed")]
    NotAnOutcome,
    #[error("the settled outcome can't be kept: {0}")]
    Io(#[from] io::Error),
}

/// What a `POST /v1/actions` comes to.
#[derive(Debug)]
pub(crate) enum Accept {
    /// New and taken: `202`, and it is queued.
    Taken,
    /// New and refused: `422`, and this outcome is kept for the key.
    Refused(Box<ActionOutcome>),
    /// Seen with the same body: the first answer again.
    Seen(ActionReply),
    /// Seen with another body: `409`, and nothing is done.
    Conflict,
}

/// What the executor may do with a queued key.
#[derive(Debug)]
pub(crate) enum Begin {
    /// `started` is on disk: call `act`. `starts` counts this one.
    Run {
        action: Box<ActionRequest>,
        starts: u32,
    },
    /// Its deadline passed while it waited: it is never started.
    Expired { deadline: Timestamp },
    /// Nothing to run (already started or final).
    Nothing,
}

#[derive(Debug)]
struct Inner {
    file: File,
    len: u64,
    /// An append failed and couldn't be cut off: the next write rewrites the journal whole.
    spoiled: bool,
    keys: HashMap<IdempotencyKey, Key>,
    compacted_at: Option<Timestamp>,
    /// In tests: the next append writes this many bytes, then fails, and so does its cut.
    #[cfg(test)]
    fault: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct KeyStore {
    dir: PathBuf,
    log: Log,
    outbox: Arc<Outbox>,
    points: Points,
    queue: UnboundedSender<IdempotencyKey>,
    inner: Mutex<Inner>,
}

impl KeyStore {
    /// Opens the store in `dir`, making it if missing; replays each key by its last record, then
    /// compacts. Keys to run are sent on `queue`, in the order they were received. Blocks on the
    /// disk.
    pub(crate) fn open(
        dir: &Path,
        log: Log,
        outbox: Arc<Outbox>,
        points: Points,
        queue: UnboundedSender<IdempotencyKey>,
        now: Timestamp,
    ) -> io::Result<Self> {
        ensure_dir(dir)?;
        let path = dir.join(JOURNAL);
        let existed = path.exists();
        let mut keys: HashMap<IdempotencyKey, Key> = HashMap::new();
        let mut order: Vec<IdempotencyKey> = Vec::new();
        let mut damaged = false;
        let mut len = 0;
        if existed {
            let file = File::open(&path)?;
            let file_len = file.metadata()?.len();
            let mut unparsable = 0;
            let scan = journal::read(BufReader::new(file), file_len, |_, payload| {
                match serde_json::from_slice::<Record>(&payload) {
                    Ok(record) => apply(&mut keys, &mut order, record),
                    Err(_) => unparsable += 1,
                }
                Ok(())
            })?;
            if !scan.damaged.is_empty() || unparsable > 0 {
                damaged = true;
                log.error(format!(
                    "actions: the journal is damaged ({} records lost): no action waiting in it \
                     will run; each becomes unknown",
                    scan.damaged.len() + unparsable
                ));
            }
            // What follows is dropped when the journal is written whole, below.
            if let Some((at, why)) = scan.stopped {
                let rest = file_len - at;
                match why {
                    Stop::Torn => log.warn(format!(
                        "actions: dropped {rest} bytes at the journal's end: a record that \
                         never finished"
                    )),
                    Stop::Unreadable => {
                        damaged = true;
                        log.error(format!(
                            "actions: the journal is damaged at byte {at}: the {rest} bytes from \
                             there are lost; no action waiting in it will run"
                        ));
                    }
                }
            }
            len = scan.end;
        }
        let file = open_append(&path)?;
        let store = Self {
            dir: dir.to_owned(),
            log,
            outbox,
            points,
            queue,
            inner: Mutex::new(Inner {
                file,
                len,
                spoiled: false,
                keys,
                compacted_at: None,
                #[cfg(test)]
                fault: None,
            }),
        };
        {
            // Replay first, so no key is dropped before its outcome is in the outbox. The
            // compaction at open always writes the journal whole, durably, folder included: a
            // torn or damaged end is gone after it, and a journal made just now has its entry
            // on disk too.
            let mut inner = store.lock();
            store.replay(&mut inner, &order, damaged, now)?;
            store.compact(&mut inner, now)?;
        }
        Ok(store)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn replay(
        &self,
        inner: &mut Inner,
        order: &[IdempotencyKey],
        damaged: bool,
        now: Timestamp,
    ) -> io::Result<()> {
        for key in order {
            let Some(state) = inner.keys.get(key) else {
                continue;
            };
            if state.outcome.is_some() {
                if state.push && !state.sent {
                    self.push_outcome(inner, key)?;
                }
                continue;
            }
            if state.starts == 0 && state.action.is_some() && !damaged {
                // Never started: it runs now, or is refused if its deadline has passed.
                let _ = self.queue.send(key.clone());
                continue;
            }
            let why = if state.starts > 0 {
                "the bridge stopped while this action ran: it may or may not have happened"
            } else {
                "the bridge's journal of actions was damaged: this action may or may not have run"
            };
            self.log.warn(format!("actions: {key} is unknown: {why}"));
            let outcome = outcome(
                key,
                ActionStatus::Unknown,
                now,
                Some(ErrorDetail::new(ErrorCode::Internal, why)),
            );
            self.finish_locked(inner, key, &outcome, true)?;
        }
        Ok(())
    }

    /// A `POST`: looks the key up, and records a new one, as one step. `refusal` is what the
    /// checks found (SPEC §9.4's `422`s). Blocks on the disk.
    pub(crate) fn accept(
        &self,
        action: ActionRequest,
        hash: String,
        refusal: Option<ErrorDetail>,
        now: Timestamp,
    ) -> io::Result<Accept> {
        let mut inner = self.lock();
        if let Some(known) = inner.keys.get(&action.idempotency_key) {
            return Ok(if known.hash == hash {
                Accept::Seen(known.reply())
            } else {
                Accept::Conflict
            });
        }
        let key = action.idempotency_key.clone();
        let deadline = action.deadline;
        if let Some(error) = refusal {
            let outcome = outcome(&key, ActionStatus::Rejected, now, Some(error));
            let item = outcome_item(&outcome)?;
            let mut buffer = Vec::new();
            frame(
                &Record::Received {
                    key: key.clone(),
                    hash: hash.clone(),
                    deadline,
                    at: now,
                    action: None,
                },
                &mut buffer,
            )?;
            frame(
                &Record::Final {
                    key: key.clone(),
                    outcome: item.clone(),
                    push: false,
                },
                &mut buffer,
            )?;
            self.append(&mut inner, &buffer, true)?;
            inner.keys.insert(
                key,
                Key {
                    hash,
                    deadline,
                    at: now,
                    action: None,
                    starts: 0,
                    outcome: Some(item),
                    push: false,
                    sent: false,
                    replaced: false,
                },
            );
            return Ok(Accept::Refused(Box::new(outcome)));
        }
        let action = Box::new(action);
        let mut buffer = Vec::new();
        frame(
            &Record::Received {
                key: key.clone(),
                hash: hash.clone(),
                deadline,
                at: now,
                action: Some(action.clone()),
            },
            &mut buffer,
        )?;
        self.append(&mut inner, &buffer, true)?;
        inner.keys.insert(
            key.clone(),
            Key {
                hash,
                deadline,
                at: now,
                action: Some(action),
                starts: 0,
                outcome: None,
                push: true,
                sent: false,
                replaced: false,
            },
        );
        self.points.at(CrashPoint::ActionReceived);
        // Under the lock, so the queue holds the keys in the order they were taken.
        let _ = self.queue.send(key);
        Ok(Accept::Taken)
    }

    /// A `GET /v1/actions/{key}`: `None` when the key was never received.
    pub(crate) fn get(&self, key: &IdempotencyKey) -> Option<ActionReply> {
        self.lock().keys.get(key).map(Key::reply)
    }

    /// Before `act`: a queued key whose deadline hasn't passed gets its `started` record,
    /// synced. One whose deadline has passed is never started. Blocks on the disk.
    pub(crate) fn begin(&self, key: &IdempotencyKey, now: Timestamp) -> io::Result<Begin> {
        let mut inner = self.lock();
        let Some(state) = inner.keys.get(key) else {
            return Ok(Begin::Nothing);
        };
        if state.outcome.is_some() || state.starts > 0 {
            return Ok(Begin::Nothing);
        }
        let Some(action) = state.action.clone() else {
            return Ok(Begin::Nothing);
        };
        if now > state.deadline {
            return Ok(Begin::Expired {
                deadline: state.deadline,
            });
        }
        let mut buffer = Vec::new();
        frame(&Record::Started { key: key.clone() }, &mut buffer)?;
        self.append(&mut inner, &buffer, true)?;
        let state = inner
            .keys
            .get_mut(key)
            .ok_or_else(|| io::Error::other("gone"))?;
        state.starts += 1;
        state.action = None;
        Ok(Begin::Run {
            action,
            starts: state.starts,
        })
    }

    /// The end of a key: its `final` record, synced; then the outcome into the outbox; then
    /// `sent`. Blocks on the disk.
    pub(crate) fn finish(
        &self,
        key: &IdempotencyKey,
        outcome: &ActionOutcome,
        now: Timestamp,
    ) -> io::Result<()> {
        let mut inner = self.lock();
        self.finish_locked(&mut inner, key, outcome, true)?;
        let due = inner
            .compacted_at
            .is_none_or(|at| elapsed(at, now) >= COMPACT_EVERY);
        if due {
            self.compact(&mut inner, now)?;
        }
        Ok(())
    }

    fn finish_locked(
        &self,
        inner: &mut Inner,
        key: &IdempotencyKey,
        outcome: &ActionOutcome,
        push: bool,
    ) -> io::Result<()> {
        if inner.keys.get(key).is_none_or(|k| k.outcome.is_some()) {
            // A key has one outcome: a second, different one is never made.
            return Ok(());
        }
        let item = outcome_item(outcome)?;
        let mut buffer = Vec::new();
        frame(
            &Record::Final {
                key: key.clone(),
                outcome: item.clone(),
                push,
            },
            &mut buffer,
        )?;
        self.append(inner, &buffer, true)?;
        if let Some(state) = inner.keys.get_mut(key) {
            state.outcome = Some(item);
            state.push = push;
            state.action = None;
        }
        self.points.at(CrashPoint::ActionFinal);
        if push {
            self.push_outcome(inner, key)?;
        }
        Ok(())
    }

    /// Replaces a key's `unknown` outcome with `outcome`, once (SPEC §12.5): its `settled`
    /// record, synced; then the outcome into the outbox; then `sent`. Refused, with nothing
    /// written, for a key never received, still running, whose outcome isn't `unknown`, or
    /// settled before. Blocks on the disk.
    pub(crate) fn settle(
        &self,
        key: &IdempotencyKey,
        outcome: &ActionOutcome,
    ) -> Result<(), SettleError> {
        let mut inner = self.lock();
        let state = inner.keys.get(key).ok_or(SettleError::NotFound)?;
        let stored = state.outcome.as_deref().ok_or(SettleError::NotFinal)?;
        if state.replaced {
            return Err(SettleError::AlreadySettled);
        }
        let status = read_outcome(stored).map(|o| o.status);
        if status != Some(ActionStatus::Unknown) {
            return Err(SettleError::NotUnknown);
        }
        let item = outcome_item(outcome)?;
        let mut buffer = Vec::new();
        frame(
            &Record::Settled {
                key: key.clone(),
                outcome: item.clone(),
            },
            &mut buffer,
        )?;
        self.append(&mut inner, &buffer, true)?;
        if let Some(state) = inner.keys.get_mut(key) {
            state.outcome = Some(item);
            state.replaced = true;
            state.sent = false;
        }
        self.push_outcome(&mut inner, key)?;
        Ok(())
    }

    /// Puts a key's stored outcome in the outbox, as stored, and notes it `sent`.
    fn push_outcome(&self, inner: &mut Inner, key: &IdempotencyKey) -> io::Result<()> {
        let Some(item) = inner.keys.get(key).and_then(|k| k.outcome.clone()) else {
            return Ok(());
        };
        self.outbox
            .push(vec![NewItem {
                kind: Kind::Outcome,
                scan: None,
                body: item.into_bytes(),
            }])
            .map_err(|e| io::Error::other(format!("the outcome of {key} can't be queued: {e}")))?;
        self.points.at(CrashPoint::ActionPushed);
        let mut buffer = Vec::new();
        frame(&Record::Sent { key: key.clone() }, &mut buffer)?;
        // Unsynced: lost, the outcome only goes again, the same.
        if let Err(e) = self.append(inner, &buffer, false) {
            self.log.warn(format!(
                "actions: {key}'s outcome is queued, but that can't be noted: {e}"
            ));
        }
        if let Some(state) = inner.keys.get_mut(key) {
            state.sent = true;
        }
        Ok(())
    }

    /// Appends `bytes`, synced when `sync`. A failed append is cut off; if the cut fails too,
    /// the journal is rewritten whole from memory before the next one.
    fn append(&self, inner: &mut Inner, bytes: &[u8], sync: bool) -> io::Result<()> {
        if inner.spoiled {
            self.rewrite(inner)?;
        }
        #[cfg(test)]
        if let Some(written) = inner.fault.take() {
            inner.file.write_all(&bytes[..written.min(bytes.len())])?;
            inner.spoiled = true;
            return Err(io::Error::new(io::ErrorKind::StorageFull, "injected"));
        }
        let written = inner
            .file
            .write_all(bytes)
            .and_then(|()| if sync { inner.file.sync_data() } else { Ok(()) });
        if let Err(e) = written {
            if let Err(cut) = inner.file.set_len(inner.len) {
                self.log.error(format!(
                    "actions: couldn't cut a failed write off the journal ({cut}): it is \
                     written whole again before the next"
                ));
                inner.spoiled = true;
            }
            return Err(e);
        }
        inner.len += bytes.len() as u64;
        Ok(())
    }

    /// Drops the keys older than [`KEEP`] whose outcome reached the outbox, and writes the rest
    /// to a new journal that replaces the old one durably.
    fn compact(&self, inner: &mut Inner, now: Timestamp) -> io::Result<()> {
        let before = inner.keys.len();
        inner
            .keys
            .retain(|_, key| !(key.settled() && elapsed(key.at, now) >= KEEP));
        if inner.keys.len() != before || inner.spoiled || inner.compacted_at.is_none() {
            self.rewrite(inner)?;
        }
        inner.compacted_at = Some(now);
        Ok(())
    }

    fn rewrite(&self, inner: &mut Inner) -> io::Result<()> {
        let mut keys: Vec<(&IdempotencyKey, &Key)> = inner.keys.iter().collect();
        keys.sort_by_key(|(_, key)| key.at);
        let mut buffer = Vec::new();
        for (name, key) in keys {
            frame(
                &Record::Received {
                    key: name.clone(),
                    hash: key.hash.clone(),
                    deadline: key.deadline,
                    at: key.at,
                    action: key.action.clone(),
                },
                &mut buffer,
            )?;
            for _ in 0..key.starts {
                frame(&Record::Started { key: name.clone() }, &mut buffer)?;
            }
            if let Some(outcome) = &key.outcome {
                frame(
                    &Record::Final {
                        key: name.clone(),
                        outcome: outcome.clone(),
                        push: key.push,
                    },
                    &mut buffer,
                )?;
                // The settled outcome is the one kept: written again as settled, so it is
                // never replaced a second time.
                if key.replaced {
                    frame(
                        &Record::Settled {
                            key: name.clone(),
                            outcome: outcome.clone(),
                        },
                        &mut buffer,
                    )?;
                }
                if key.sent {
                    frame(&Record::Sent { key: name.clone() }, &mut buffer)?;
                }
            }
        }
        let path = self.dir.join(JOURNAL);
        write_durably(&path, &buffer)?;
        inner.file = open_append(&path)?;
        inner.len = buffer.len() as u64;
        inner.spoiled = false;
        Ok(())
    }

    #[cfg(test)]
    fn starts(&self, key: &IdempotencyKey) -> Option<u32> {
        self.lock().keys.get(key).map(|k| k.starts)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().keys.len()
    }

    #[cfg(test)]
    fn fail_next_append(&self, written: usize) {
        self.lock().fault = Some(written);
    }
}

/// Applies a record read at open to the keys.
fn apply(keys: &mut HashMap<IdempotencyKey, Key>, order: &mut Vec<IdempotencyKey>, record: Record) {
    match record {
        Record::Received {
            key,
            hash,
            deadline,
            at,
            action,
        } => {
            if !keys.contains_key(&key) {
                order.push(key.clone());
            }
            keys.insert(
                key,
                Key {
                    hash,
                    deadline,
                    at,
                    action,
                    starts: 0,
                    outcome: None,
                    push: true,
                    sent: false,
                    replaced: false,
                },
            );
        }
        Record::Started { key } => {
            if let Some(state) = keys.get_mut(&key) {
                state.starts += 1;
                state.action = None;
            }
        }
        Record::Final { key, outcome, push } => {
            if let Some(state) = keys.get_mut(&key)
                && state.outcome.is_none()
            {
                state.outcome = Some(outcome);
                state.push = push;
                state.action = None;
            }
        }
        Record::Settled { key, outcome } => {
            if let Some(state) = keys.get_mut(&key)
                && state.outcome.is_some()
                && !state.replaced
            {
                state.outcome = Some(outcome);
                state.replaced = true;
                state.sent = false;
            }
        }
        Record::Sent { key } => {
            if let Some(state) = keys.get_mut(&key) {
                state.sent = true;
            }
        }
    }
}

fn frame(record: &Record, out: &mut Vec<u8>) -> io::Result<()> {
    let payload = serde_json::to_vec(record).map_err(io::Error::other)?;
    journal::frame(&payload, out)
}

pub(crate) fn outcome(
    key: &IdempotencyKey,
    status: ActionStatus,
    at: Timestamp,
    error: Option<ErrorDetail>,
) -> ActionOutcome {
    ActionOutcome {
        idempotency_key: key.clone(),
        status,
        at,
        receipt: None,
        error,
    }
}

/// The outbox item for an outcome: `{"type": "action", …}` (SPEC §8.4).
fn outcome_item(outcome: &ActionOutcome) -> io::Result<String> {
    serde_json::to_string(&Outcome::Action(outcome.clone())).map_err(io::Error::other)
}

/// How long from `from` to `to`; zero when `to` is earlier.
pub(crate) fn elapsed(from: Timestamp, to: Timestamp) -> Duration {
    Duration::try_from(to.as_jiff().duration_since(from.as_jiff())).unwrap_or(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::sdk::outbox::DEFAULT_CAP;

    const START: &str = "2026-12-15T10:00:00Z";

    fn at(hours: i64) -> Timestamp {
        let start: jiff::Timestamp = START.parse().unwrap();
        Timestamp::from(start + jiff::SignedDuration::from_hours(hours))
    }

    fn key(n: u32) -> IdempotencyKey {
        IdempotencyKey::try_from(format!("act_01JFAX3K6Q0W8M9V2B7N4C{n:04}")).unwrap()
    }

    fn action(n: u32) -> ActionRequest {
        serde_json::from_value(json!({
            "idempotency_key": key(n).as_str(),
            "kind": "test.echo",
            "payload": {"text": format!("hello {n}")},
            "deadline": "2026-12-15T10:20:00Z"
        }))
        .unwrap()
    }

    fn hash(action: &ActionRequest) -> String {
        action.payload_hash().unwrap().to_string()
    }

    struct Opened {
        store: KeyStore,
        outbox: Arc<Outbox>,
        queued: UnboundedReceiver<IdempotencyKey>,
    }

    impl Opened {
        fn queued(&mut self) -> Vec<IdempotencyKey> {
            let mut keys = Vec::new();
            while let Ok(key) = self.queued.try_recv() {
                keys.push(key);
            }
            keys
        }

        /// The outcomes waiting in the outbox, read.
        fn outcomes(&self) -> Vec<Value> {
            self.bodies()
                .iter()
                .flat_map(|body| {
                    let body: Value = serde_json::from_str(body).unwrap();
                    body["outcomes"].as_array().cloned().unwrap_or_default()
                })
                .collect()
        }

        /// The push bodies waiting in the outbox, as they will go.
        fn bodies(&self) -> Vec<String> {
            let mut all = Vec::new();
            while let Some(batch) = self.outbox.next_batch().unwrap() {
                all.push(String::from_utf8(batch.body.clone()).unwrap());
                self.outbox.delivered(&batch, &[]).unwrap();
            }
            all
        }
    }

    fn open(dir: &Path, now: Timestamp) -> Opened {
        let outbox =
            Arc::new(Outbox::open(&dir.join("outbox"), DEFAULT_CAP, Log::to(|_, _| {})).unwrap());
        let (queue, queued) = unbounded_channel();
        let store = KeyStore::open(
            &dir.join("actions"),
            Log::to(|_, _| {}),
            outbox.clone(),
            Points::default(),
            queue,
            now,
        )
        .unwrap();
        Opened {
            store,
            outbox,
            queued,
        }
    }

    fn succeeded(n: u32, now: Timestamp) -> ActionOutcome {
        outcome(&key(n), ActionStatus::Succeeded, now, None)
    }

    fn take(store: &KeyStore, n: u32, now: Timestamp) {
        let action = action(n);
        let hash = hash(&action);
        assert!(matches!(
            store.accept(action, hash, None, now).unwrap(),
            Accept::Taken
        ));
    }

    #[test]
    fn a_key_seen_again_gets_the_first_answer_and_another_body_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let mut opened = open(dir.path(), at(0));
        take(&opened.store, 1, at(0));
        assert_eq!(opened.queued(), [key(1)]);
        let again = action(1);
        let same = hash(&again);
        assert!(matches!(
            opened.store.accept(again, same, None, at(0)).unwrap(),
            Accept::Seen(ActionReply::Pending)
        ));
        let mut other = action(1);
        other.payload = json!({"text": "something else"});
        let other_hash = hash(&other);
        assert!(matches!(
            opened.store.accept(other, other_hash, None, at(0)).unwrap(),
            Accept::Conflict
        ));
        assert!(opened.queued().is_empty(), "queued once");
    }

    /// Point 8: a `final` that never reached the outbox goes at the next open, byte for byte.
    #[test]
    fn a_final_outcome_not_yet_in_the_outbox_goes_at_the_next_open_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let stored;
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            opened.store.begin(&key(1), at(0)).unwrap();
            let mut inner = opened.store.lock();
            // `final` only: as if the bridge died before the outbox took it.
            let done = succeeded(1, at(0));
            stored = outcome_item(&done).unwrap();
            let mut buffer = Vec::new();
            frame(
                &Record::Final {
                    key: key(1),
                    outcome: stored.clone(),
                    push: true,
                },
                &mut buffer,
            )
            .unwrap();
            opened.store.append(&mut inner, &buffer, true).unwrap();
        }
        let mut opened = open(dir.path(), at(1));
        assert!(opened.queued().is_empty());
        assert_eq!(opened.bodies(), [format!("{{\"outcomes\":[{stored}]}}")]);
        // Sent now: the next open sends nothing.
        drop(opened);
        assert!(open(dir.path(), at(2)).outcomes().is_empty());
    }

    /// Key `n`, taken, started and finished `unknown`, its outcome drained from the outbox.
    fn unknown_key(opened: &Opened, n: u32) {
        take(&opened.store, n, at(0));
        opened.store.begin(&key(n), at(0)).unwrap();
        let unknown = outcome(&key(n), ActionStatus::Unknown, at(0), None);
        opened.store.finish(&key(n), &unknown, at(0)).unwrap();
        assert_eq!(opened.outcomes().len(), 1);
    }

    fn journal_len(dir: &Path) -> u64 {
        fs::metadata(dir.join("actions").join(JOURNAL))
            .unwrap()
            .len()
    }

    /// SPEC §12.5: an `unknown` replaced once. The settled outcome goes once, is what GET
    /// answers, and goes again at the next open, byte for byte, if it never reached the outbox.
    #[test]
    fn a_settle_replaces_an_unknown_once_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let settled = {
            let opened = open(dir.path(), at(0));
            unknown_key(&opened, 1);
            let done = succeeded(1, at(1));
            opened.store.settle(&key(1), &done).unwrap();
            let item = outcome_item(&done).unwrap();
            assert_eq!(opened.bodies(), [format!("{{\"outcomes\":[{item}]}}")]);
            assert!(matches!(
                opened.store.get(&key(1)),
                Some(ActionReply::Final { outcome }) if *outcome == done
            ));
            item
        };
        // Sent: the next open sends nothing.
        assert!(open(dir.path(), at(2)).outcomes().is_empty());

        // `settled` on disk, but not in the outbox: as if the bridge died between them.
        let dir = tempfile::tempdir().unwrap();
        let stored = {
            let opened = open(dir.path(), at(0));
            unknown_key(&opened, 1);
            let failed = outcome(
                &key(1),
                ActionStatus::Failed,
                at(1),
                Some(ErrorDetail::new(ErrorCode::NotFound, "the thread is gone")),
            );
            let item = outcome_item(&failed).unwrap();
            let mut inner = opened.store.lock();
            let mut buffer = Vec::new();
            frame(
                &Record::Settled {
                    key: key(1),
                    outcome: item.clone(),
                },
                &mut buffer,
            )
            .unwrap();
            opened.store.append(&mut inner, &buffer, true).unwrap();
            item
        };
        assert_ne!(stored, settled);
        let opened = open(dir.path(), at(2));
        assert_eq!(opened.bodies(), [format!("{{\"outcomes\":[{stored}]}}")]);
        // Once settled, always: the open compacted the journal, and kept that it was.
        assert!(matches!(
            opened.store.settle(&key(1), &succeeded(1, at(2))),
            Err(SettleError::AlreadySettled)
        ));
        drop(opened);
        let opened = open(dir.path(), at(3));
        assert!(opened.outcomes().is_empty());
        assert!(matches!(
            opened.store.settle(&key(1), &succeeded(1, at(3))),
            Err(SettleError::AlreadySettled)
        ));
    }

    /// A second settle, a settle of an outcome that isn't `unknown`, of a key never received
    /// or still running: each refused, with nothing written or sent.
    #[test]
    fn a_settle_is_refused_unless_the_outcome_is_an_unsettled_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(dir.path(), at(0));
        unknown_key(&opened, 1);
        opened.store.settle(&key(1), &succeeded(1, at(1))).unwrap();
        assert_eq!(opened.outcomes().len(), 1);

        take(&opened.store, 2, at(0));
        opened.store.begin(&key(2), at(0)).unwrap();
        opened
            .store
            .finish(&key(2), &succeeded(2, at(0)), at(0))
            .unwrap();
        take(&opened.store, 3, at(0));
        assert_eq!(opened.outcomes().len(), 1);

        let before = journal_len(dir.path());
        for (n, refused) in [
            (1, "AlreadySettled"),
            (2, "NotUnknown"),
            (3, "NotFinal"),
            (4, "NotFound"),
        ] {
            let error = opened
                .store
                .settle(&key(n), &succeeded(n, at(1)))
                .unwrap_err();
            assert_eq!(format!("{error:?}"), refused, "key {n}");
        }
        assert_eq!(journal_len(dir.path()), before, "nothing written");
        assert!(opened.outcomes().is_empty(), "nothing sent");
        assert!(matches!(
            opened.store.get(&key(2)),
            Some(ActionReply::Final { outcome }) if outcome.status == ActionStatus::Succeeded
        ));
    }

    #[test]
    fn a_started_key_is_unknown_after_a_restart_and_never_runs_again() {
        let dir = tempfile::tempdir().unwrap();
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            take(&opened.store, 2, at(0));
            assert!(matches!(
                opened.store.begin(&key(1), at(0)).unwrap(),
                Begin::Run { starts: 1, .. }
            ));
        }
        let mut opened = open(dir.path(), at(0));
        assert_eq!(opened.queued(), [key(2)], "only the one never started");
        let outcomes = opened.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["idempotency_key"], key(1).as_str());
        assert_eq!(outcomes[0]["status"], "unknown");
        assert!(matches!(
            opened.store.begin(&key(1), at(0)).unwrap(),
            Begin::Nothing
        ));
    }

    #[test]
    fn a_key_whose_deadline_passed_in_the_queue_is_never_started() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(dir.path(), at(0));
        take(&opened.store, 1, at(0));
        assert!(matches!(
            opened.store.begin(&key(1), at(1)).unwrap(),
            Begin::Expired { .. }
        ));
        assert_eq!(opened.store.starts(&key(1)), Some(0));
    }

    #[test]
    fn a_refusal_is_kept_as_the_outcome_and_never_pushed() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut opened = open(dir.path(), at(0));
            let action = action(1);
            let hash = hash(&action);
            let refused = opened
                .store
                .accept(
                    action,
                    hash,
                    Some(ErrorDetail::new(ErrorCode::Expired, "late")),
                    at(0),
                )
                .unwrap();
            assert!(matches!(refused, Accept::Refused(_)));
            assert!(opened.queued().is_empty());
            assert!(opened.outcomes().is_empty());
        }
        let mut opened = open(dir.path(), at(0));
        assert!(opened.queued().is_empty());
        assert!(opened.outcomes().is_empty());
        let Some(ActionReply::Final { outcome }) = opened.store.get(&key(1)) else {
            panic!("no final answer")
        };
        assert_eq!(outcome.status, ActionStatus::Rejected);
        // Settled: it goes once it is 8 days old.
        drop(opened);
        assert_eq!(open(dir.path(), at(8 * 24)).store.len(), 0);
    }

    #[test]
    fn keys_are_kept_8_days_with_how_often_they_ran() {
        let dir = tempfile::tempdir().unwrap();
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            opened.store.begin(&key(1), at(0)).unwrap();
            opened
                .store
                .finish(&key(1), &succeeded(1, at(0)), at(0))
                .unwrap();
        }
        let opened = open(dir.path(), at(8 * 24 - 1));
        assert_eq!(
            opened.store.starts(&key(1)),
            Some(1),
            "kept, with its start"
        );
        assert!(matches!(
            opened.store.get(&key(1)),
            Some(ActionReply::Final { .. })
        ));
        drop(opened);
        let opened = open(dir.path(), at(8 * 24));
        assert_eq!(opened.store.get(&key(1)), None);
    }

    /// A key whose outcome never reached the outbox is kept whatever its age: the replay at
    /// open pushes it first, and only then may compaction drop it.
    #[test]
    fn an_old_started_key_is_pushed_as_unknown_before_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            opened.store.begin(&key(1), at(0)).unwrap();
        }
        let opened = open(dir.path(), at(9 * 24));
        let outcomes = opened.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["status"], "unknown");
        assert_eq!(opened.store.len(), 0, "dropped once pushed");
    }

    #[test]
    fn compaction_at_runtime_waits_a_day_and_keeps_what_isnt_settled() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(dir.path(), at(0));
        take(&opened.store, 1, at(0));
        take(&opened.store, 2, at(0));
        opened.store.begin(&key(1), at(0)).unwrap();
        opened
            .store
            .finish(&key(1), &succeeded(1, at(0)), at(23))
            .unwrap();
        // Key 2 waits in the queue past 8 days; key 1 is settled and old.
        take(&opened.store, 3, at(9 * 24));
        opened.store.begin(&key(3), at(9 * 24)).unwrap();
        opened
            .store
            .finish(&key(3), &succeeded(3, at(9 * 24)), at(9 * 24))
            .unwrap();
        assert_eq!(opened.store.get(&key(1)), None);
        assert!(opened.store.get(&key(2)).is_some(), "not settled: kept");
        assert!(opened.store.get(&key(3)).is_some());
    }

    /// The journal cut at every byte, as a crash can leave it: no key that has a `started`
    /// record is queued again, and a key whose `final` is whole is never `unknown`.
    #[test]
    fn a_journal_cut_at_every_byte_never_runs_an_action_twice() {
        let dir = tempfile::tempdir().unwrap();
        let journal_path = dir.path().join("actions").join(JOURNAL);
        let (a_end, b_end, started_end, final_end);
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            a_end = fs::metadata(&journal_path).unwrap().len();
            take(&opened.store, 2, at(0));
            b_end = fs::metadata(&journal_path).unwrap().len();
            opened.store.begin(&key(2), at(0)).unwrap();
            started_end = fs::metadata(&journal_path).unwrap().len();
            opened
                .store
                .finish(&key(2), &succeeded(2, at(0)), at(0))
                .unwrap();
            let mut sent = Vec::new();
            frame(&Record::Sent { key: key(2) }, &mut sent).unwrap();
            final_end = fs::metadata(&journal_path).unwrap().len() - sent.len() as u64;
        }
        let whole = fs::read(&journal_path).unwrap();
        // Each cut is a store opened afresh, a few syncs each: eight threads share the cuts.
        let check = |cut: usize| {
            let case = tempfile::tempdir().unwrap();
            fs::create_dir_all(case.path().join("actions")).unwrap();
            fs::write(case.path().join("actions").join(JOURNAL), &whole[..cut]).unwrap();
            let mut opened = open(case.path(), at(0));
            let queued = opened.queued();
            let outcomes = opened.outcomes();
            let cut = cut as u64;
            for key in &queued {
                assert_eq!(opened.store.starts(key), Some(0), "cut {cut}: {key} ran");
            }
            assert_eq!(queued.contains(&key(1)), cut >= a_end, "cut {cut}");
            assert_eq!(
                queued.contains(&key(2)),
                (b_end..started_end).contains(&cut),
                "cut {cut}"
            );
            let of_2: Vec<&Value> = outcomes
                .iter()
                .filter(|o| o["idempotency_key"] == key(2).as_str())
                .collect();
            let expected = if (started_end..final_end).contains(&cut) {
                vec!["unknown"]
            } else if (final_end..whole.len() as u64).contains(&cut) {
                vec!["succeeded"]
            } else {
                vec![]
            };
            let got: Vec<&str> = of_2.iter().map(|o| o["status"].as_str().unwrap()).collect();
            assert_eq!(got, expected, "cut {cut}");
        };
        std::thread::scope(|scope| {
            for first in 0..8 {
                let check = &check;
                let len = whole.len();
                scope.spawn(move || {
                    for cut in (first..=len).step_by(8) {
                        check(cut);
                    }
                });
            }
        });
    }

    /// A key's outcome is never replaced, whatever comes after it.
    #[test]
    fn a_key_with_a_final_outcome_never_gets_another() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(dir.path(), at(0));
        take(&opened.store, 1, at(0));
        opened.store.begin(&key(1), at(0)).unwrap();
        opened
            .store
            .finish(&key(1), &succeeded(1, at(0)), at(0))
            .unwrap();
        let unknown = outcome(&key(1), ActionStatus::Unknown, at(1), None);
        opened.store.finish(&key(1), &unknown, at(1)).unwrap();
        let statuses: Vec<Value> = opened
            .outcomes()
            .iter()
            .map(|o| o["status"].clone())
            .collect();
        assert_eq!(statuses, [json!("succeeded")]);
        let Some(ActionReply::Final { outcome }) = opened.store.get(&key(1)) else {
            panic!("no final answer")
        };
        assert_eq!(outcome.status, ActionStatus::Succeeded);
    }

    /// A damaged record may have been a `started`: then no key waiting in the journal runs.
    #[test]
    fn a_damaged_journal_runs_nothing_again() {
        let dir = tempfile::tempdir().unwrap();
        let journal_path = dir.path().join("actions").join(JOURNAL);
        let started_at;
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            started_at = fs::metadata(&journal_path).unwrap().len();
            opened.store.begin(&key(1), at(0)).unwrap();
            take(&opened.store, 2, at(0));
        }
        let mut bytes = fs::read(&journal_path).unwrap();
        // A byte inside key 1's `started` payload: its check fails, and records follow it.
        bytes[started_at as usize + 14] ^= 0xff;
        fs::write(&journal_path, &bytes).unwrap();
        let mut opened = open(dir.path(), at(0));
        assert!(opened.queued().is_empty(), "nothing runs again");
        let statuses: Vec<Value> = opened
            .outcomes()
            .iter()
            .map(|o| o["status"].clone())
            .collect();
        assert_eq!(statuses, [json!("unknown"), json!("unknown")]);
    }

    /// A failed write that can't be cut off is never read as a record: the journal is written
    /// whole again first.
    #[test]
    fn a_write_that_cant_be_cut_off_is_replaced_by_the_whole_journal() {
        let dir = tempfile::tempdir().unwrap();
        {
            let opened = open(dir.path(), at(0));
            take(&opened.store, 1, at(0));
            opened.store.fail_next_append(10);
            let action = action(2);
            let hash = hash(&action);
            assert!(opened.store.accept(action, hash, None, at(0)).is_err());
            take(&opened.store, 3, at(0));
        }
        let mut opened = open(dir.path(), at(0));
        assert_eq!(opened.queued(), [key(1), key(3)]);
        assert_eq!(opened.store.get(&key(2)), None, "never taken");
    }
}
