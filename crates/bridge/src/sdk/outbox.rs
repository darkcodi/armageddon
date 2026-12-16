//! The durable outbox (SPEC §17.1): every event, scan report and outcome the bridge pushes
//! waits here, on disk, until the daemon has answered for it.
//!
//! # On disk
//!
//! `STATE_DIR/outbox/` holds segments `00000001.seg`, `00000002.seg`, …, each a
//! [journal](super::journal) of records:
//! - an **item**: `[kind][seq: u64 LE][scan id length: u16 LE][scan id][body]`, where the body is
//!   the item's JSON as it is pushed, and the scan id, for an event or a report, is the scan it
//!   belongs to;
//! - a **taint**: `[4][scan id length][scan id]`: an event of that scan was rejected, so its
//!   report goes as `partial` (§11.2: a rejected event isn't delivered);
//! - a **floor**: `[5][seq: u64 LE]`, first in every segment: the next `seq` when it was made.
//!   The active segment is never deleted, so `seq`s never go back, even once every item is
//!   delivered and its segment gone.
//!
//! `delivered` holds the highest `seq` the daemon has answered for. It is replaced by a rename
//! and not synced: after a power cut it may be old, empty, garbage or missing, and each of those
//! reads as "nothing delivered", so the outbox sends again from its oldest segment. The daemon
//! takes duplicates (events by id, reports by scan id, outcomes as the same outcome). An old
//! `delivered` that comes back is smaller than any `seq` given since, thanks to the floor, so
//! it only sends again what was delivered.
//!
//! # Durability
//!
//! [`Outbox::push`] appends every record of the call in one write and `sync_data`s before it
//! returns, and a new segment's folder entry is synced before anything is written to it, so
//! what was accepted survives a `kill -9` and a power cut. A crash mid-append leaves a torn tail,
//! which opening cuts off: those records were never accepted. A bad record anywhere else is real
//! damage: it is logged as an error, and the records around it are kept.
//!
//! # Order and locking
//!
//! Assigning `seq` and appending are one step under one lock, so the records of the file, the
//! `seq`s and the queue all have the same order, whoever pushes (the server, the scheduler, the
//! bridge's own tasks) and while the pusher reads. A call's items are contiguous. Delivery is
//! strict FIFO by `seq`, one batch at a time, so a scan's events (pushed with its report, before
//! it) are delivered before the report is sent, and anything queued before an outcome before it.
//!
//! # Two copies
//!
//! The SDK's lock on the state folder ([`super::lock`]) is what keeps a second copy of the
//! bridge out of it. Each item read back is checked to be its own record before it is sent, and
//! a mismatch reads the outbox again from disk: that catches anything else that changes a
//! segment under a running outbox.
//!
//! # Bytes it didn't write
//!
//! Before each append, the active segment must end where this bridge's last record ended (one
//! `fstat`). If it doesn't, the segment changed under it: that is logged, the outbox is read
//! again from disk, and the append goes to a new segment, so every record sits where its entry
//! says. A read again compares what it read back with what was waiting: each item that was
//! waiting and can't be read back is lost, named in one error line, never sent; a lost event
//! taints its scan's report (`partial`, §11.2), and the bridge shows `degraded` until it
//! restarts. At open, bytes past the active segment's last whole record are cut, as above.
//!
//! # The cap
//!
//! At [`Outbox::cap`] bytes waiting, a call with events is refused whole ([`PushError::Full`]),
//! and nothing of it is written: its scan is then reported `failed` and scanned again later.
//! Reports, outcomes and taints are always taken: they are small, and an outcome is what keeps
//! an action's answer truthful.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use armageddon_proto::ScanId;
use armageddon_proto::limits::{
    MAX_EVENTS_PER_BATCH, MAX_OUTCOMES_PER_BATCH, MAX_PUSH_BODY_BYTES, MAX_SCANS_PER_BATCH,
};
use serde_json::Value;

use super::fsutil::{ensure_dir, open_append, sync_dir, write_lightly};
use super::journal::{self, Stop};
use super::log::Log;

/// A new segment is started once the active one passes this.
pub(crate) const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
/// How much may wait before events are refused.
pub const DEFAULT_CAP: u64 = 256 * 1024 * 1024;
/// The largest item: one that fits in a push body alone, envelope included.
pub const MAX_ITEM_BYTES: usize = MAX_PUSH_BODY_BYTES - 1024;

const TAINT: u8 = 4;
const FLOOR: u8 = 5;
const DELIVERED: &str = "delivered";

/// What a tainted report says in its `error`.
pub(crate) const TAINT_MESSAGE: &str =
    "events of this scan were rejected by the daemon or lost before they were sent";
/// How many lost items the line naming them lists before "and N more".
const LOST_NAMED: usize = 10;

/// What an item is, and so where it is pushed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Event,
    Scan,
    Outcome,
}

impl Kind {
    fn tag(self) -> u8 {
        match self {
            Self::Event => 1,
            Self::Scan => 2,
            Self::Outcome => 3,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Event,
            2 => Self::Scan,
            3 => Self::Outcome,
            _ => return None,
        })
    }

    /// The endpoint it is pushed to (SPEC §8.2–§8.4).
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Event => "/v1/events",
            Self::Scan => "/v1/scans",
            Self::Outcome => "/v1/outcomes",
        }
    }

    /// What it is, in a log line.
    fn noun(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Scan => "scan report",
            Self::Outcome => "outcome",
        }
    }

    /// The field of the push body that holds the items.
    pub(crate) fn field(self) -> &'static str {
        match self {
            Self::Event => "events",
            Self::Scan => "scans",
            Self::Outcome => "outcomes",
        }
    }

    /// How many go in one batch (SPEC §18).
    pub(crate) fn per_batch(self) -> usize {
        match self {
            Self::Event => MAX_EVENTS_PER_BATCH,
            Self::Scan => MAX_SCANS_PER_BATCH,
            Self::Outcome => MAX_OUTCOMES_PER_BATCH,
        }
    }
}

/// An item to push: its kind, the scan it belongs to, and its JSON.
#[derive(Clone, Debug)]
pub(crate) struct NewItem {
    pub(crate) kind: Kind,
    pub(crate) scan: Option<ScanId>,
    pub(crate) body: Vec<u8>,
}

/// A waiting item: where its record is on disk, and the record's check, which identifies it
/// whole (its kind, `seq`, scan and body): what is read back is sent only if it is that record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
    pub(crate) scan: Option<ScanId>,
    segment: u32,
    /// Where its record's frame starts in the segment.
    at: u64,
    /// Its body's length.
    len: u32,
    check: journal::Check,
}

impl Entry {
    /// The same record: what `delivered` removes, as two copies of a bridge can give two items
    /// one `seq`.
    pub(crate) fn is(&self, other: &Entry) -> bool {
        self.segment == other.segment && self.at == other.at && self.check == other.check
    }
}

/// Why an item couldn't be read back.
#[derive(Debug)]
enum ReadError {
    /// What is on disk at its place isn't its record: the outbox changed under this bridge.
    Changed(String),
    Io(io::Error),
}

/// A batch ready to push: the items it holds, in order, and its body.
#[derive(Debug)]
pub(crate) struct Batch {
    pub(crate) kind: Kind,
    pub(crate) entries: Vec<Entry>,
    pub(crate) body: Vec<u8>,
}

impl Batch {
    /// Whether each of its items is one of `items`: a batch sent again, or what is left of it.
    pub(crate) fn within(&self, items: &[Entry]) -> bool {
        self.entries
            .iter()
            .all(|e| items.iter().any(|item| item.is(e)))
    }

    /// The batch, named without its content: its kind and count, its `seq` (its first and last
    /// when it has several), and where its first record is on disk.
    pub(crate) fn described(&self) -> String {
        let (Some(first), Some(last)) = (self.entries.first(), self.entries.last()) else {
            return format!("an empty batch of {}", self.kind.field());
        };
        let field = self.kind.field();
        let what = if self.entries.len() == 1 {
            field.strip_suffix('s').unwrap_or(field)
        } else {
            field
        };
        let seq = if first.seq == last.seq {
            format!("seq {}", first.seq)
        } else {
            format!("seq {} to {}", first.seq, last.seq)
        };
        format!(
            "{} {what} ({seq}, the first in segment {} at byte {})",
            self.entries.len(),
            first.segment,
            first.at
        )
    }
}

/// Why a push wasn't taken.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The outbox is at its cap, and events wait until it drains.
    #[error("the outbox is full")]
    Full,
    /// One item is larger than a push body can carry.
    #[error("an item of {bytes} bytes is larger than a push can carry")]
    TooLarge { bytes: usize },
    #[error("the item couldn't be encoded: {0}")]
    Encode(String),
    /// The disk refused the call. Part of it may still be delivered, after the bridge restarts
    /// (at least once, SPEC §17.1), so pushing the same events again is safe: the daemon keeps
    /// one of each id (§10).
    #[error("the outbox couldn't be written: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Default)]
struct Segment {
    /// The highest `seq` of an item in it.
    last_seq: u64,
    taints: BTreeSet<ScanId>,
}

#[derive(Debug)]
struct Inner {
    segments: BTreeMap<u32, Segment>,
    active: u32,
    file: File,
    active_len: u64,
    /// A failed append couldn't be cut off the active segment: it takes nothing more, and the
    /// next append starts a new one.
    spoiled: bool,
    #[cfg(test)]
    fault: Option<Fault>,
    queue: VecDeque<Entry>,
    next_seq: u64,
    delivered: u64,
    /// Scans with a rejected event whose report hasn't been delivered yet.
    taints: BTreeSet<ScanId>,
    pending_bytes: u64,
    /// Items accepted and then lost, unreadable on disk, since this process opened the outbox.
    lost: u64,
    /// The next look at the active segment's length fails, in tests.
    #[cfg(test)]
    stat_fails: bool,
}

/// A failure for the next append, in tests: its first `written` bytes reach the file, then the
/// write fails, and so does the cut.
#[cfg(test)]
#[derive(Debug)]
struct Fault {
    written: usize,
}

#[derive(Debug)]
pub(crate) struct Outbox {
    dir: PathBuf,
    cap: u64,
    segment_bytes: u64,
    log: Log,
    inner: Mutex<Inner>,
}

impl Outbox {
    /// Opens the outbox in `dir`, making it if it is missing.
    pub(crate) fn open(dir: &Path, cap: u64, log: Log) -> io::Result<Self> {
        Self::open_with(dir, cap, SEGMENT_BYTES, log)
    }

    pub(crate) fn open_with(
        dir: &Path,
        cap: u64,
        segment_bytes: u64,
        log: Log,
    ) -> io::Result<Self> {
        ensure_dir(dir)?;
        let delivered = read_delivered(dir, &log);
        let loaded = load(dir, delivered, &log, Mode::Open)?;
        let next_seq = loaded.max_seq.max(delivered) + 1;
        let (file, active_len) = if loaded.active_len == 0 {
            // A crash while the segment was being made cut off its floor: it starts again.
            let file = create_segment(dir, loaded.last, next_seq)?;
            let len = file.metadata()?.len();
            (file, len)
        } else {
            (
                open_append(&segment_path(dir, loaded.last))?,
                loaded.active_len,
            )
        };
        let outbox = Self {
            dir: dir.to_owned(),
            cap,
            segment_bytes,
            log,
            inner: Mutex::new(Inner {
                segments: loaded.segments,
                active: loaded.last,
                file,
                active_len,
                spoiled: false,
                #[cfg(test)]
                fault: None,
                queue: loaded.queue.into(),
                next_seq,
                delivered,
                taints: loaded.taints,
                pending_bytes: loaded.pending_bytes,
                lost: 0,
                #[cfg(test)]
                stat_fails: false,
            }),
        };
        {
            let mut inner = outbox.lock();
            outbox.compact(&mut inner)?;
        }
        Ok(outbox)
    }

    /// Reads the outbox again from disk, in place: what is on disk no longer matches what this
    /// process holds, so another copy may be writing the folder. As [`Outbox::open`] reads it,
    /// but never cutting a torn tail (another copy may be mid-append: this one starts a new
    /// segment instead), with this copy's own `delivered` (another copy writes the note too),
    /// and deleting nothing. `next_seq` never goes back.
    ///
    /// Each item that was waiting and isn't read back is lost: it is named in one error line,
    /// counted in [`Outbox::lost`], and a lost event taints its scan's report, which goes as
    /// `partial`, since an event goes before its report.
    fn reload(&self, inner: &mut Inner) -> io::Result<()> {
        let loaded = load(&self.dir, inner.delivered, &self.log, Mode::Reload)?;
        let found: BTreeSet<(u64, journal::Check)> =
            loaded.queue.iter().map(|e| (e.seq, e.check)).collect();
        let lost: Vec<Entry> = inner
            .queue
            .iter()
            .filter(|e| !found.contains(&(e.seq, e.check)))
            .cloned()
            .collect();
        inner.file = open_append(&segment_path(&self.dir, loaded.last))?;
        inner.active = loaded.last;
        inner.active_len = loaded.active_len;
        inner.spoiled = loaded.torn || loaded.active_len == 0;
        inner.segments = loaded.segments;
        inner.queue = loaded.queue.into();
        inner.taints = loaded.taints;
        inner.pending_bytes = loaded.pending_bytes;
        inner.next_seq = inner.next_seq.max(loaded.max_seq + 1);
        if !lost.is_empty() {
            self.name_lost(inner, &lost);
        }
        Ok(())
    }

    /// `lost` were accepted and can't be read back: says which, and taints the scans of the
    /// lost events whose report still waits.
    fn name_lost(&self, inner: &mut Inner, lost: &[Entry]) {
        let mut named: Vec<String> = lost
            .iter()
            .take(LOST_NAMED)
            .map(|e| match &e.scan {
                Some(scan) => format!("seq {} ({}, scan {})", e.seq, e.kind.noun(), scan.as_str()),
                None => format!("seq {} ({})", e.seq, e.kind.noun()),
            })
            .collect();
        if lost.len() > LOST_NAMED {
            named.push(format!("and {} more", lost.len() - LOST_NAMED));
        }
        let (count, are) = match lost.len() {
            1 => ("1 item".to_owned(), "is"),
            n => (format!("{n} items"), "are"),
        };
        self.log.error(format!(
            "outbox: {count} this bridge accepted {are} no longer readable, so never sent: {}",
            named.join(", ")
        ));
        inner.lost += lost.len() as u64;

        let reported: BTreeSet<&ScanId> = inner
            .queue
            .iter()
            .filter(|e| e.kind == Kind::Scan)
            .filter_map(|e| e.scan.as_ref())
            .collect();
        let scans: BTreeSet<ScanId> = lost
            .iter()
            .filter(|e| e.kind == Kind::Event)
            .filter_map(|e| e.scan.as_ref())
            .filter(|scan| reported.contains(scan) && !inner.taints.contains(*scan))
            .cloned()
            .collect();
        if scans.is_empty() {
            return;
        }
        if let Err(e) = self.note_taints(inner, scans.iter().cloned().collect()) {
            self.log.error(format!(
                "outbox: the scans of the lost events can't be noted ({e}); their reports go \
                 partial until the bridge restarts"
            ));
            inner.taints.extend(scans);
        }
    }

    /// Before an append: the active segment must end where this bridge's last record did. If it
    /// doesn't, bytes this bridge didn't write are there (or its own are gone): the outbox is
    /// read again, and the segment takes nothing more, so the append goes to a new one.
    fn ends_where_it_wrote(&self, inner: &mut Inner) -> io::Result<()> {
        if inner.spoiled {
            return Ok(());
        }
        #[cfg(test)]
        if std::mem::take(&mut inner.stat_fails) {
            return Err(io::Error::other(
                "injected: the segment's length can't be read",
            ));
        }
        let len = inner.file.metadata()?.len();
        if len == inner.active_len {
            return Ok(());
        }
        let why = format!(
            "segment {} ends at byte {len}, where this bridge's last record ended at byte {}",
            inner.active, inner.active_len
        );
        self.changed(inner, &why)?;
        inner.spoiled = true;
        Ok(())
    }

    /// Notes durably that `scans`' reports go `partial`: a taint record each.
    fn note_taints(&self, inner: &mut Inner, scans: Vec<ScanId>) -> io::Result<()> {
        if scans.is_empty() {
            return Ok(());
        }
        let mut buffer = Vec::new();
        for scan in &scans {
            let id = scan.as_str().as_bytes();
            let mut payload = vec![TAINT];
            payload.extend_from_slice(
                &u16::try_from(id.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            );
            payload.extend_from_slice(id);
            journal::frame(&payload, &mut buffer)?;
        }
        self.ends_where_it_wrote(inner)?;
        self.roll_if_needed(inner)?;
        self.append(inner, &buffer)?;
        let active = inner.active;
        if let Some(segment) = inner.segments.get_mut(&active) {
            segment.taints.extend(scans.iter().cloned());
        }
        inner.taints.extend(scans);
        Ok(())
    }

    /// The outbox changed under this bridge: says so, and reads it again.
    fn changed(&self, inner: &mut Inner, why: &str) -> io::Result<()> {
        self.log.error(format!(
            "outbox: the outbox changed under this bridge ({why}): another copy may be writing \
             its folder; read again from disk"
        ));
        self.reload(inner)
    }

    /// Reads the outbox again from disk after the daemon couldn't read a batch of it (a `400
    /// invalid_json`): what goes next is read back and checked afresh.
    pub(crate) fn reload_after_unreadable(&self) -> io::Result<()> {
        let mut inner = self.lock();
        self.reload(&mut inner)
    }

    #[cfg(test)]
    fn fail_next_append(&self, written: usize) {
        self.lock().fault = Some(Fault { written });
    }

    #[cfg(test)]
    fn fail_next_stat(&self) {
        self.lock().stat_fails = true;
    }

    /// How many items this process accepted and then lost, unreadable on disk.
    pub(crate) fn lost(&self) -> u64 {
        self.lock().lost
    }

    pub(crate) fn cap(&self) -> u64 {
        self.cap
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock leaves the queue as it was before the step: the file
        // is the truth, and the step is only applied to memory after it succeeded.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Appends `items` durably, in order, as one step: when it returns `Ok`, they are on disk,
    /// and they go out after everything pushed before them. Blocks on the disk.
    pub(crate) fn push(&self, items: Vec<NewItem>) -> Result<(), PushError> {
        if items.is_empty() {
            return Ok(());
        }
        if let Some(item) = items.iter().find(|i| i.body.len() > MAX_ITEM_BYTES) {
            return Err(PushError::TooLarge {
                bytes: item.body.len(),
            });
        }
        let incoming: u64 = items.iter().map(|i| i.body.len() as u64).sum();
        let mut inner = self.lock();
        self.ends_where_it_wrote(&mut inner)?;
        if items.iter().any(|i| i.kind == Kind::Event)
            && inner.pending_bytes.saturating_add(incoming) > self.cap
        {
            return Err(PushError::Full);
        }
        self.roll_if_needed(&mut inner)?;

        let mut buffer = Vec::new();
        let mut entries = Vec::with_capacity(items.len());
        for (i, item) in items.into_iter().enumerate() {
            let seq = inner.next_seq + i as u64;
            let scan = item.scan.as_ref().map_or("", |s| s.as_str()).as_bytes();
            let scan_len = u16::try_from(scan.len()).map_err(io::Error::other)?;
            let mut payload = Vec::with_capacity(11 + scan.len() + item.body.len());
            payload.push(item.kind.tag());
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.extend_from_slice(&scan_len.to_le_bytes());
            payload.extend_from_slice(scan);
            payload.extend_from_slice(&item.body);
            let start = buffer.len() as u64;
            journal::frame(&payload, &mut buffer)?;
            entries.push(Entry {
                seq,
                kind: item.kind,
                scan: item.scan,
                segment: inner.active,
                at: inner.active_len + start,
                len: u32::try_from(item.body.len()).map_err(io::Error::other)?,
                check: journal::check(&payload),
            });
        }
        let count = entries.len() as u64;
        if let Err(e) = self.append(&mut inner, &buffer) {
            // Whole records of this call may be left on disk, in a spoiled segment, and come
            // back at the next open: their `seq`s are never used again.
            if inner.spoiled {
                inner.next_seq += count;
            }
            return Err(e.into());
        }

        let last_seq = inner.next_seq + count - 1;
        let active = inner.active;
        if let Some(segment) = inner.segments.get_mut(&active) {
            segment.last_seq = last_seq;
        }
        inner.next_seq += count;
        inner.pending_bytes += incoming;
        inner.queue.extend(entries);
        Ok(())
    }

    /// Writes `bytes` at the end of the active segment and syncs it. On failure the segment is
    /// cut back, so a half-written call never reads as accepted. If the cut fails too (a full
    /// disk can refuse both), the segment is spoiled: it takes nothing more, since the file's
    /// end is no longer where the next record's offsets say, and the next append rolls.
    fn append(&self, inner: &mut Inner, bytes: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if let Some(fault) = inner.fault.take() {
            let part = &bytes[..fault.written.min(bytes.len())];
            inner.file.write_all(part)?;
            self.spoil(inner, &io::Error::other("injected: the cut fails too"));
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "injected: the disk is full",
            ));
        }
        let written = inner
            .file
            .write_all(bytes)
            .and_then(|()| inner.file.sync_data());
        if let Err(e) = written {
            if let Err(cut) = inner.file.set_len(inner.active_len) {
                self.spoil(inner, &cut);
            }
            return Err(e);
        }
        inner.active_len += bytes.len() as u64;
        Ok(())
    }

    fn spoil(&self, inner: &mut Inner, cut: &io::Error) {
        self.log.error(format!(
            "outbox: couldn't cut a failed append off segment {} ({cut}): it takes nothing more",
            inner.active
        ));
        inner.spoiled = true;
    }

    fn roll_if_needed(&self, inner: &mut Inner) -> io::Result<()> {
        if inner.active_len < self.segment_bytes && !inner.spoiled {
            return Ok(());
        }
        let next = inner.active + 1;
        inner.file = create_segment(&self.dir, next, inner.next_seq)?;
        inner.active = next;
        inner.active_len = inner.file.metadata()?.len();
        inner.spoiled = false;
        inner.segments.insert(next, Segment::default());
        Ok(())
    }

    /// Whether anything is waiting.
    pub(crate) fn is_empty(&self) -> bool {
        self.lock().queue.is_empty()
    }

    /// How many bytes of items wait.
    pub(crate) fn pending_bytes(&self) -> u64 {
        self.lock().pending_bytes
    }

    /// The next batch, with nothing refused: [`Self::next_batch_of`]`(None)`.
    #[cfg(test)]
    pub(crate) fn next_batch(&self) -> io::Result<Option<Batch>> {
        self.next_batch_of(None)
    }

    /// The next batch: the longest run of one kind at the head of the queue, within SPEC §18's
    /// count and its 8 MiB body. A report whose scan is tainted goes as `partial`.
    ///
    /// While the queue starts with items of `refused` (a batch the daemon couldn't read), only
    /// those: it is sent again as it was, and what joined it since goes in the next batch, once.
    /// A queue that no longer starts with one of them gives its next batch as usual.
    ///
    /// Every item in it is read back and checked to be its own record first. If one isn't, the
    /// outbox changed under this bridge: it says so, reads itself again from disk, and builds
    /// the batch again; a second mismatch is an error, tried again after the pusher's backoff.
    pub(crate) fn next_batch_of(&self, refused: Option<&[Entry]>) -> io::Result<Option<Batch>> {
        match self.try_next_batch(refused)? {
            Ok(batch) => Ok(batch),
            Err(why) => {
                {
                    let mut inner = self.lock();
                    self.changed(&mut inner, &why)?;
                }
                self.try_next_batch(refused)?.map_err(|why| {
                    io::Error::other(format!(
                        "the outbox changed under this bridge again ({why})"
                    ))
                })
            }
        }
    }

    /// The next batch, or `Err` with why an item of it isn't its record on disk.
    fn try_next_batch(
        &self,
        refused: Option<&[Entry]>,
    ) -> io::Result<Result<Option<Batch>, String>> {
        let (candidates, taints) = {
            let inner = self.lock();
            let Some(front) = inner.queue.front() else {
                return Ok(Ok(None));
            };
            let kind = front.kind;
            let of = |e: &Entry| refused.is_some_and(|items| items.iter().any(|r| r.is(e)));
            let again = of(front);
            let candidates: Vec<Entry> = inner
                .queue
                .iter()
                .take_while(|e| e.kind == kind && (!again || of(e)))
                .take(kind.per_batch())
                .cloned()
                .collect();
            let taints: BTreeSet<ScanId> = candidates
                .iter()
                .filter_map(|e| e.scan.as_ref())
                .filter(|scan| kind == Kind::Scan && inner.taints.contains(*scan))
                .cloned()
                .collect();
            (candidates, taints)
        };
        let Some(kind) = candidates.first().map(|e| e.kind) else {
            return Ok(Ok(None));
        };

        let open = format!("{{\"{}\":[", kind.field());
        let mut body = open.clone().into_bytes();
        let mut entries = Vec::new();
        let mut files: HashMap<u32, File> = HashMap::new();
        for entry in candidates {
            let mut item = match self.read_item(&mut files, &entry) {
                Ok(item) => item,
                Err(ReadError::Changed(why)) => return Ok(Err(why)),
                Err(ReadError::Io(e)) => return Err(e),
            };
            if let Some(scan) = &entry.scan
                && taints.contains(scan)
            {
                item = tainted(&item);
            }
            let separator = usize::from(!entries.is_empty());
            if !entries.is_empty() && body.len() + separator + item.len() + 2 > MAX_PUSH_BODY_BYTES
            {
                break;
            }
            if separator == 1 {
                body.push(b',');
            }
            body.extend_from_slice(&item);
            entries.push(entry);
        }
        body.extend_from_slice(b"]}");
        Ok(Ok(Some(Batch {
            kind,
            entries,
            body,
        })))
    }

    /// `entry`'s body, read back from its record: only if the record at its place is whole and
    /// is its own (its length, its check, its kind, `seq` and scan).
    fn read_item(
        &self,
        files: &mut HashMap<u32, File>,
        entry: &Entry,
    ) -> Result<Vec<u8>, ReadError> {
        let changed = |why: String| {
            ReadError::Changed(format!(
                "segment {} at byte {}: {why}",
                entry.segment, entry.at
            ))
        };
        let file = match files.entry(entry.segment) {
            std::collections::hash_map::Entry::Occupied(file) => file.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                match File::open(segment_path(&self.dir, entry.segment)) {
                    Ok(file) => slot.insert(file),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Err(changed("the segment is gone".to_owned()));
                    }
                    Err(e) => return Err(ReadError::Io(e)),
                }
            }
        };
        let short = |e: io::Error| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                changed("the segment ends before the record does".to_owned())
            } else {
                ReadError::Io(e)
            }
        };
        let scan_len = entry.scan.as_ref().map_or(0, |s| s.as_str().len());
        let header_len = 11 + scan_len;
        let want = header_len + entry.len as usize;
        let mut frame = [0u8; journal::HEADER];
        file.read_exact_at(&mut frame, entry.at).map_err(short)?;
        let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        if len != want {
            return Err(changed(format!(
                "a record of {len} bytes where one of {want} was written"
            )));
        }
        let mut payload = vec![0u8; want];
        file.read_exact_at(&mut payload, entry.at + journal::HEADER as u64)
            .map_err(short)?;
        let check = journal::check(&payload);
        if frame[4..] != check || check != entry.check {
            return Err(changed("another record, or a damaged one".to_owned()));
        }
        match parse_record(entry.segment, entry.at, check, &payload) {
            Some(Record::Item(found))
                if found.seq == entry.seq
                    && found.kind == entry.kind
                    && found.scan == entry.scan => {}
            _ => {
                return Err(changed(format!("not item {} as it was written", entry.seq)));
            }
        }
        payload.drain(..header_len);
        Ok(payload)
    }

    /// The daemon has answered for `batch`: it is done, and `rejected_scans` are the scans of
    /// its rejected events, whose reports must not say `complete`. Their taints are on disk
    /// before the batch counts as delivered.
    pub(crate) fn delivered(&self, batch: &Batch, rejected_scans: &[ScanId]) -> io::Result<()> {
        let Some(last) = batch.entries.last().map(|e| e.seq) else {
            return Ok(());
        };
        let mut inner = self.lock();
        let new_taints: Vec<ScanId> = {
            let queued: BTreeSet<&ScanId> = inner
                .queue
                .iter()
                .filter(|e| e.kind == Kind::Scan && e.seq > last)
                .filter_map(|e| e.scan.as_ref())
                .collect();
            rejected_scans
                .iter()
                .filter(|scan| queued.contains(scan) && !inner.taints.contains(*scan))
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        self.note_taints(&mut inner, new_taints).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("the rejected scans can't be noted ({e}); the batch goes again"),
            )
        })?;

        // Exactly the batch's items: two copies of a bridge can give two items one `seq`, and
        // the other may not be sent yet.
        // They are the queue's head, in order, unless it was read again in between.
        for sent in &batch.entries {
            let at = if inner.queue.front().is_some_and(|e| e.is(sent)) {
                Some(0)
            } else {
                inner.queue.iter().position(|e| e.is(sent))
            };
            let Some(entry) = at.and_then(|at| inner.queue.remove(at)) else {
                continue;
            };
            inner.pending_bytes -= u64::from(entry.len);
            if entry.kind == Kind::Scan
                && let Some(scan) = &entry.scan
            {
                inner.taints.remove(scan);
            }
        }
        // Delivered up to `last`, but never as far as an item still waiting: a later open, and
        // compaction, skip what is at or below the note.
        let waiting = inner.queue.iter().map(|e| e.seq).min();
        let delivered = waiting.map_or(last, |first| last.min(first.saturating_sub(1)));
        let delivered = delivered.max(inner.delivered);
        inner.delivered = delivered;
        if let Err(e) = write_lightly(&self.dir.join(DELIVERED), delivered.to_string().as_bytes()) {
            self.log.warn(format!(
                "outbox: couldn't note what was delivered ({e}); it may be sent again"
            ));
        }
        self.compact(&mut inner).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "a delivered segment can't be deleted ({e}); trying again after the next batch"
                ),
            )
        })
    }

    /// Deletes every segment before the active one whose items are all delivered and which
    /// holds no taint still needed.
    fn compact(&self, inner: &mut Inner) -> io::Result<()> {
        let done: Vec<u32> = inner
            .segments
            .iter()
            .filter(|(number, segment)| {
                **number != inner.active
                    && segment.last_seq <= inner.delivered
                    && segment.taints.is_disjoint(&inner.taints)
            })
            .map(|(number, _)| *number)
            .collect();
        for number in &done {
            match fs::remove_file(segment_path(&self.dir, *number)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            inner.segments.remove(number);
        }
        if !done.is_empty() {
            sync_dir(&self.dir)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn queue(&self) -> Vec<Entry> {
        self.lock().queue.iter().cloned().collect()
    }

    #[cfg(test)]
    fn segments(&self) -> Vec<u32> {
        self.lock().segments.keys().copied().collect()
    }
}

enum Record {
    Item(Entry),
    Taint(ScanId),
    Floor(u64),
}

/// How [`load`] reads: at open, alone, or again under a running outbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// The folder is this process's: a torn tail of the active segment is cut off.
    Open,
    /// Another copy may be writing: nothing is changed on disk.
    Reload,
}

/// What [`load`] found.
struct Loaded {
    segments: BTreeMap<u32, Segment>,
    /// The active segment: the last.
    last: u32,
    /// Every item after `delivered`, by `seq`, then where it is.
    queue: Vec<Entry>,
    /// The taints of scans whose report waits.
    taints: BTreeSet<ScanId>,
    pending_bytes: u64,
    /// The highest `seq` given, by an item or a floor.
    max_seq: u64,
    /// Where the active segment's good records end.
    active_len: u64,
    /// The active segment ends in bytes that aren't a whole record, left there.
    torn: bool,
}

/// Reads every segment of the outbox in `dir`: what is waiting after `delivered`.
fn load(dir: &Path, delivered: u64, log: &Log, mode: Mode) -> io::Result<Loaded> {
    let mut numbers = segment_numbers(dir)?;
    if numbers.is_empty() {
        create_segment(dir, 1, delivered + 1)?;
        numbers.push(1);
    }
    let last = numbers.last().copied().unwrap_or(1);

    let mut segments = BTreeMap::new();
    let mut queue = Vec::new();
    let mut all_taints = BTreeSet::new();
    let mut max_seq = 0;
    let mut active_len = 0;
    let mut torn = false;
    for &number in &numbers {
        let path = segment_path(dir, number);
        let file = match File::open(&path) {
            Ok(file) => file,
            // Deleted since it was listed, by another copy's compaction: nothing of it waits.
            Err(e) if mode == Mode::Reload && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let file_len = file.metadata()?.len();
        let mut segment = Segment::default();
        let mut unparsable = Vec::new();
        let scan = journal::read_records(BufReader::new(file), file_len, |at, check, payload| {
            match parse_record(number, at, check, &payload) {
                Some(Record::Item(entry)) => {
                    segment.last_seq = segment.last_seq.max(entry.seq);
                    max_seq = max_seq.max(entry.seq);
                    if entry.seq > delivered {
                        queue.push(entry);
                    }
                }
                Some(Record::Taint(scan)) => {
                    segment.taints.insert(scan.clone());
                    all_taints.insert(scan);
                }
                Some(Record::Floor(next)) => max_seq = max_seq.max(next.saturating_sub(1)),
                None => unparsable.push(at),
            }
            Ok(())
        })?;
        let name = path.display();
        // Said as what stands, not as news: the segment is read again at every open until
        // what is readable in it is delivered and it is deleted.
        for offset in scan.damaged.iter().chain(&unparsable) {
            log.error(format!(
                "outbox: {name} has a damaged record at byte {offset}: skipped, so what it held \
                 isn't sent; the rest are kept"
            ));
        }
        if number == last {
            if let Some((at, why)) = scan.stopped {
                let cut = file_len - at;
                if mode == Mode::Reload {
                    // Perhaps another copy's append on its way: left as it is.
                    torn = true;
                } else {
                    match why {
                        Stop::Torn => log.warn(format!(
                            "outbox: cut {cut} bytes off the end of {name}: an append that never \
                             finished, so never accepted"
                        )),
                        Stop::Unreadable => log.error(format!(
                            "outbox: {name} is damaged at byte {at}: cut the {cut} bytes from there"
                        )),
                    }
                    let file = fs::OpenOptions::new().write(true).open(&path)?;
                    file.set_len(scan.end)?;
                    file.sync_data()?;
                }
            }
            active_len = scan.end;
        } else if let Some((at, why)) = scan.stopped {
            let rest = file_len - at;
            match why {
                // What a failed append leaves when it can't be cut off (`Outbox::append`).
                Stop::Torn => log.warn(format!(
                    "outbox: {name} ends in {rest} bytes of an append that never finished, \
                     so never accepted: skipped"
                )),
                Stop::Unreadable => log.error(format!(
                    "outbox: {name} is damaged from byte {at}: its last {rest} bytes are \
                     skipped, so what they held isn't sent; the records before them are kept"
                )),
            }
        }
        segments.insert(number, segment);
    }

    queue.sort_by_key(|entry| (entry.seq, entry.segment, entry.at));
    let queued_scans: BTreeSet<&ScanId> = queue
        .iter()
        .filter(|e| e.kind == Kind::Scan)
        .filter_map(|e| e.scan.as_ref())
        .collect();
    let taints = all_taints
        .iter()
        .filter(|scan| queued_scans.contains(scan))
        .cloned()
        .collect();
    let pending_bytes = queue.iter().map(|e| u64::from(e.len)).sum();
    Ok(Loaded {
        segments,
        last,
        queue,
        taints,
        pending_bytes,
        max_seq,
        active_len,
        torn,
    })
}

/// The record whose frame starts at `at` in `segment`, with its check and its payload.
fn parse_record(segment: u32, at: u64, check: journal::Check, payload: &[u8]) -> Option<Record> {
    let (&tag, rest) = payload.split_first()?;
    if tag == FLOOR {
        return Some(Record::Floor(u64::from_le_bytes(rest.try_into().ok()?)));
    }
    if tag == TAINT {
        let (len, rest) = rest.split_at_checked(2)?;
        let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
        let id = std::str::from_utf8(rest.get(..len)?).ok()?;
        return ScanId::try_from(id).ok().map(Record::Taint);
    }
    let kind = Kind::from_tag(tag)?;
    let (seq, rest) = rest.split_at_checked(8)?;
    let seq = u64::from_le_bytes(seq.try_into().ok()?);
    let (len, rest) = rest.split_at_checked(2)?;
    let scan_len = usize::from(u16::from_le_bytes([len[0], len[1]]));
    let scan = rest.get(..scan_len)?;
    let scan = if scan.is_empty() {
        None
    } else {
        Some(ScanId::try_from(std::str::from_utf8(scan).ok()?).ok()?)
    };
    let body_len = rest.len() - scan_len;
    Some(Record::Item(Entry {
        seq,
        kind,
        scan,
        segment,
        at,
        len: u32::try_from(body_len).ok()?,
        check,
    }))
}

/// A report whose scan had events rejected: `partial` with an error saying so, unless it
/// already says less than `complete`.
fn tainted(report: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(report) else {
        return report.to_vec();
    };
    if value.get("status").and_then(Value::as_str) != Some("complete") {
        return report.to_vec();
    }
    value["status"] = Value::from("partial");
    value["error"] = serde_json::json!({ "code": "invalid_field", "message": TAINT_MESSAGE });
    serde_json::to_vec(&value).unwrap_or_else(|_| report.to_vec())
}

fn read_delivered(dir: &Path, log: &Log) -> u64 {
    match fs::read_to_string(dir.join(DELIVERED)) {
        Ok(text) => match text.trim().parse() {
            Ok(seq) => seq,
            Err(_) => {
                log.warn(
                    "outbox: the note of what was delivered is unreadable; sending everything \
                     kept again",
                );
                0
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => {
            log.warn(format!(
                "outbox: the note of what was delivered can't be read ({e}); sending everything \
                 kept again"
            ));
            0
        }
    }
}

fn segment_path(dir: &Path, number: u32) -> PathBuf {
    dir.join(format!("{number:08}.seg"))
}

fn segment_numbers(dir: &Path) -> io::Result<Vec<u32>> {
    let mut numbers = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(number) = name.strip_suffix(".seg")
            && number.len() == 8
            && number.bytes().all(|b| b.is_ascii_digit())
            && let Ok(number) = number.parse()
        {
            numbers.push(number);
        }
    }
    numbers.sort_unstable();
    Ok(numbers)
}

/// A new segment holding only its floor, `next_seq`, durable with its folder entry before
/// anything else is written to it.
fn create_segment(dir: &Path, number: u32, next_seq: u64) -> io::Result<File> {
    let mut file = open_append(&segment_path(dir, number))?;
    let mut payload = vec![FLOOR];
    payload.extend_from_slice(&next_seq.to_le_bytes());
    let mut record = Vec::new();
    journal::frame(&payload, &mut record)?;
    file.write_all(&record)?;
    file.sync_data()?;
    sync_dir(dir)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::sdk::log::Level;

    type Lines = Arc<Mutex<Vec<(Level, String)>>>;

    fn logged() -> (Log, Lines) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        let log = Log::to(move |level, text| seen.lock().unwrap().push((level, text.to_owned())));
        (log, lines)
    }

    fn item(kind: Kind, scan: Option<&str>, body: &str) -> NewItem {
        NewItem {
            kind,
            scan: scan.map(|s| ScanId::try_from(s).unwrap()),
            body: body.as_bytes().to_vec(),
        }
    }

    fn event(n: u32) -> NewItem {
        item(Kind::Event, None, &format!("{{\"id\":\"e{n}\"}}"))
    }

    fn open(dir: &Path) -> Outbox {
        Outbox::open(dir, DEFAULT_CAP, logged().0).unwrap()
    }

    fn bodies(outbox: &Outbox) -> Vec<String> {
        let mut all = Vec::new();
        let mut files = HashMap::new();
        for entry in outbox.queue() {
            let Ok(body) = outbox.read_item(&mut files, &entry) else {
                panic!("item {} can't be read back", entry.seq);
            };
            all.push(String::from_utf8(body).unwrap());
        }
        all
    }

    /// Takes every batch the way the pusher does, answering each as delivered.
    fn drain(outbox: &Outbox) -> Vec<(Kind, String)> {
        let mut sent = Vec::new();
        while let Some(batch) = outbox.next_batch().unwrap() {
            sent.push((batch.kind, String::from_utf8(batch.body.clone()).unwrap()));
            outbox.delivered(&batch, &[]).unwrap();
        }
        sent
    }

    #[test]
    fn what_was_pushed_survives_a_crash_in_order() {
        let dir = tempfile::tempdir().unwrap();
        {
            let outbox = open(dir.path());
            outbox.push(vec![event(1), event(2)]).unwrap();
            outbox
                .push(vec![item(Kind::Scan, Some("s-1"), "{\"scan_id\":\"s-1\"}")])
                .unwrap();
            outbox
                .push(vec![item(Kind::Outcome, None, "{\"o\":1}")])
                .unwrap();
            // Dropped without a word: what a `kill -9` leaves.
        }
        let outbox = open(dir.path());
        assert_eq!(
            bodies(&outbox),
            [
                "{\"id\":\"e1\"}",
                "{\"id\":\"e2\"}",
                "{\"scan_id\":\"s-1\"}",
                "{\"o\":1}"
            ]
        );
        let seqs: Vec<u64> = outbox.queue().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
        assert_eq!(
            drain(&outbox),
            [
                (
                    Kind::Event,
                    "{\"events\":[{\"id\":\"e1\"},{\"id\":\"e2\"}]}".into()
                ),
                (Kind::Scan, "{\"scans\":[{\"scan_id\":\"s-1\"}]}".into()),
                (Kind::Outcome, "{\"outcomes\":[{\"o\":1}]}".into()),
            ]
        );
        drop(outbox);
        assert!(open(dir.path()).is_empty(), "delivered items came back");
    }

    /// A crash can cut the active segment at any byte. What opening keeps is exactly the calls
    /// whose append had finished, and pushing goes on after them.
    #[test]
    fn an_active_segment_cut_at_every_byte_keeps_the_finished_calls() {
        let dir = tempfile::tempdir().unwrap();
        let mut ends = Vec::new();
        {
            let outbox = open(dir.path());
            for n in 1..=4 {
                outbox.push(vec![event(n)]).unwrap();
                ends.push(fs::metadata(segment_path(dir.path(), 1)).unwrap().len());
            }
        }
        let whole = fs::read(segment_path(dir.path(), 1)).unwrap();
        for cut in 0..=whole.len() {
            let scratch = tempfile::tempdir().unwrap();
            fs::write(segment_path(scratch.path(), 1), &whole[..cut]).unwrap();
            let outbox = open(scratch.path());
            let finished = ends.iter().filter(|end| **end as usize <= cut).count();
            let expected: Vec<String> = (1..=finished)
                .map(|n| format!("{{\"id\":\"e{n}\"}}"))
                .collect();
            assert_eq!(bodies(&outbox), expected, "cut at {cut}");
            outbox.push(vec![event(9)]).unwrap();
            drop(outbox);
            let reopened = open(scratch.path());
            assert_eq!(
                bodies(&reopened).last().map(String::as_str),
                Some("{\"id\":\"e9\"}"),
                "cut at {cut}"
            );
            assert_eq!(bodies(&reopened).len(), finished + 1, "cut at {cut}");
        }
    }

    /// After a power cut the note of what was delivered may be empty, garbage or gone. Each
    /// reads as "nothing delivered": everything still kept goes again, once each, in order.
    #[test]
    fn a_lost_note_of_delivery_sends_everything_kept_again_once_in_order() {
        for damage in ["empty", "garbage", "gone"] {
            let dir = tempfile::tempdir().unwrap();
            {
                let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, logged().0).unwrap();
                for n in 1..=6 {
                    outbox.push(vec![event(n)]).unwrap();
                }
                // Deliver the first batch only: e1..e6 are one batch, so deliver it whole,
                // then queue more.
                let batch = outbox.next_batch().unwrap().unwrap();
                outbox.delivered(&batch, &[]).unwrap();
                outbox.push(vec![event(7)]).unwrap();
            }
            let note = dir.path().join(DELIVERED);
            match damage {
                "empty" => fs::write(&note, b"").unwrap(),
                "garbage" => fs::write(&note, b"\x00\xffnot a number").unwrap(),
                _ => fs::remove_file(&note).unwrap(),
            }
            let (log, lines) = logged();
            let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, log).unwrap();
            let got = bodies(&outbox);
            // Delivered segments were deleted when delivery was noted; what is left goes again.
            let seqs: Vec<u64> = outbox.queue().iter().map(|e| e.seq).collect();
            let mut sorted = seqs.clone();
            sorted.dedup();
            assert_eq!(seqs, sorted, "{damage}: in order, once each");
            assert_eq!(
                got.last().map(String::as_str),
                Some("{\"id\":\"e7\"}"),
                "{damage}"
            );
            assert!(
                got.len() >= 2,
                "{damage}: the kept segment goes again: {got:?}"
            );
            if damage == "garbage" {
                assert!(lines.lock().unwrap().iter().any(|(l, _)| *l == Level::Warn));
            }
        }
    }

    /// The same, with no segment deleted yet: every item comes back.
    #[test]
    fn a_lost_note_resends_every_item_still_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        {
            let outbox = open(dir.path());
            outbox.push(vec![event(1), event(2)]).unwrap();
            outbox
                .push(vec![item(Kind::Outcome, None, "{\"o\":1}")])
                .unwrap();
            let batch = outbox.next_batch().unwrap().unwrap();
            outbox.delivered(&batch, &[]).unwrap();
            assert_eq!(bodies(&outbox), ["{\"o\":1}"]);
        }
        fs::write(dir.path().join(DELIVERED), b"").unwrap();
        let outbox = open(dir.path());
        assert_eq!(
            bodies(&outbox),
            ["{\"id\":\"e1\"}", "{\"id\":\"e2\"}", "{\"o\":1}"]
        );
    }

    /// A full disk can refuse an append part way and then refuse to cut it off. The segment
    /// takes nothing more: the next push starts a new one, and its batch and a reopen hold
    /// exactly what was accepted.
    #[test]
    fn an_append_that_cant_be_cut_off_spoils_its_segment_and_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox.push(vec![event(1)]).unwrap();
        outbox.fail_next_append(20);
        assert!(outbox.push(vec![event(9)]).is_err());
        outbox.push(vec![event(2)]).unwrap();
        assert_eq!(outbox.segments(), [1, 2]);

        let batch = outbox.next_batch().unwrap().unwrap();
        assert_eq!(
            String::from_utf8(batch.body.clone()).unwrap(),
            "{\"events\":[{\"id\":\"e1\"},{\"id\":\"e2\"}]}"
        );
        drop(outbox);
        assert!(lines.lock().unwrap().iter().any(|(level, text)| {
            *level == Level::Error && text.contains("it takes nothing more")
        }));

        let (log, lines) = logged();
        let reopened = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        assert_eq!(bodies(&reopened), ["{\"id\":\"e1\"}", "{\"id\":\"e2\"}"]);
        let lines = lines.lock().unwrap();
        assert!(
            lines.iter().any(|(level, text)| *level == Level::Warn
                && text.contains("never accepted")
                && !text.contains("lost")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|(level, _)| *level == Level::Error),
            "{lines:?}"
        );
    }

    /// A refused call that left whole records behind in a spoiled segment: they come back at
    /// the next open, at least once as for any refused push, before what was accepted after
    /// them, and never under a `seq` used again.
    #[test]
    fn whole_records_left_by_a_refused_call_never_share_a_seq() {
        let dir = tempfile::tempdir().unwrap();
        {
            let outbox = open(dir.path());
            outbox.push(vec![event(1)]).unwrap();
            // e8's record is whole; e9's is cut.
            let whole = journal_len(&event(8));
            outbox.fail_next_append(whole + 5);
            assert!(outbox.push(vec![event(8), event(9)]).is_err());
            outbox.push(vec![event(2)]).unwrap();
        }
        let outbox = open(dir.path());
        let seqs: Vec<u64> = outbox.queue().iter().map(|e| e.seq).collect();
        let mut unique = seqs.clone();
        unique.dedup();
        assert_eq!(seqs, unique, "a seq used twice");
        assert_eq!(
            drain(&outbox),
            [(
                Kind::Event,
                "{\"events\":[{\"id\":\"e1\"},{\"id\":\"e8\"},{\"id\":\"e2\"}]}".to_owned()
            )]
        );
    }

    /// The bytes an item's record takes in a segment.
    fn journal_len(item: &NewItem) -> usize {
        let mut framed = Vec::new();
        let payload = vec![0u8; 11 + item.body.len()];
        journal::frame(&payload, &mut framed).unwrap();
        framed.len()
    }

    /// After a power cut an old note of what was delivered can come back. `seq`s never go back,
    /// even once every segment with items is gone, so an old note never covers a new item.
    #[test]
    fn an_old_note_of_delivery_never_covers_a_new_item() {
        let dir = tempfile::tempdir().unwrap();
        let rejected = ScanId::try_from("s-1").unwrap();
        {
            let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, logged().0).unwrap();
            outbox
                .push(vec![
                    item(Kind::Event, Some("s-1"), "{\"id\":\"e1\"}"),
                    item(Kind::Scan, Some("s-1"), "{\"status\":\"complete\"}"),
                ])
                .unwrap();
            // The taint rolls to a new segment, which holds no item.
            let events = outbox.next_batch().unwrap().unwrap();
            outbox.delivered(&events, &[rejected]).unwrap();
            let report = outbox.next_batch().unwrap().unwrap();
            outbox.delivered(&report, &[]).unwrap();
            assert_eq!(
                outbox.segments().len(),
                1,
                "only the taint's segment is left"
            );
        }
        let old_note = fs::read(dir.path().join(DELIVERED)).unwrap();
        assert_eq!(old_note, b"2");
        fs::write(dir.path().join(DELIVERED), b"").unwrap();
        {
            let outbox = open(dir.path());
            outbox.push(vec![event(3)]).unwrap();
            assert!(outbox.queue()[0].seq > 2, "{:?}", outbox.queue());
        }
        fs::write(dir.path().join(DELIVERED), old_note).unwrap();
        assert_eq!(bodies(&open(dir.path())), ["{\"id\":\"e3\"}"]);
    }

    /// A batch is named by its `seq`: one, or its first and last.
    #[test]
    fn a_batch_says_one_seq_or_its_first_and_last() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push(vec![event(1)]).unwrap();
        let one = outbox.next_batch().unwrap().unwrap().described();
        assert!(
            one.starts_with("1 event (seq 1, the first in segment 1 at byte "),
            "{one}"
        );
        outbox.push(vec![event(2), event(3)]).unwrap();
        let three = outbox.next_batch().unwrap().unwrap().described();
        assert!(
            three.starts_with("3 events (seq 1 to 3, the first in segment 1 at byte "),
            "{three}"
        );
    }

    /// Three events pushed in segments of 64 bytes, and segment 1's first record (e1) damaged
    /// with a good record after it (e100, seq 100), so the damage isn't its tail.
    fn damaged_in_segment_1(dir: &Path) {
        {
            let outbox = Outbox::open_with(dir, DEFAULT_CAP, 64, logged().0).unwrap();
            for n in 1..=3 {
                outbox.push(vec![event(n)]).unwrap();
            }
            assert!(outbox.segments().len() >= 2, "{:?}", outbox.segments());
        }
        // Damage the first record of the first segment (a byte of its body).
        let first = segment_path(dir, 1);
        let mut bytes = fs::read(&first).unwrap();
        bytes[30] ^= 0xff;
        // Give the first segment a second record after it, so the damage isn't its tail.
        let mut extra = Vec::new();
        let mut payload = vec![Kind::Event.tag()];
        payload.extend_from_slice(&100u64.to_le_bytes());
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.extend_from_slice(b"{\"id\":\"e100\"}");
        journal::frame(&payload, &mut extra).unwrap();
        bytes.extend_from_slice(&extra);
        fs::write(&first, bytes).unwrap();
    }

    /// The lines that name damage.
    fn damage_lines(lines: &Lines) -> Vec<(Level, String)> {
        let lines = lines.lock().unwrap();
        lines
            .iter()
            .filter(|(_, text)| text.contains("damaged"))
            .cloned()
            .collect()
    }

    /// A bad record before the last segment's tail is damage: logged as an error, as what
    /// stands, and every other record kept.
    #[test]
    fn a_damaged_record_in_an_earlier_segment_is_logged_and_the_rest_kept() {
        let dir = tempfile::tempdir().unwrap();
        damaged_in_segment_1(dir.path());
        let (log, lines) = logged();
        let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, log).unwrap();
        let got = bodies(&outbox);
        assert!(!got.contains(&"{\"id\":\"e1\"}".to_owned()), "{got:?}");
        for kept in ["{\"id\":\"e2\"}", "{\"id\":\"e3\"}", "{\"id\":\"e100\"}"] {
            assert!(got.contains(&kept.to_owned()), "{kept} lost: {got:?}");
        }
        let segment = segment_path(dir.path(), 1);
        assert_eq!(
            damage_lines(&lines),
            [(
                Level::Error,
                format!(
                    "outbox: {} has a damaged record at byte 21: skipped, so what it held isn't \
                     sent; the rest are kept",
                    segment.display()
                )
            )]
        );
    }

    /// A segment that held a damaged record is deleted once all that is readable in it is
    /// delivered: the note says the last `seq` delivered, nothing is sent again, the next push
    /// follows it, and a later open says nothing of the damage.
    #[test]
    fn a_segment_with_a_damaged_record_goes_once_the_rest_is_delivered() {
        let dir = tempfile::tempdir().unwrap();
        damaged_in_segment_1(dir.path());
        {
            let (log, lines) = logged();
            let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, log).unwrap();
            assert_eq!(damage_lines(&lines).len(), 1);
            let sent: Vec<String> = drain(&outbox).into_iter().map(|(_, body)| body).collect();
            for kept in ["e2", "e3", "e100"] {
                assert!(sent.iter().any(|b| b.contains(kept)), "{kept}: {sent:?}");
            }
            assert!(!sent.iter().any(|b| b.contains("\"e1\"")), "{sent:?}");
            assert!(!outbox.segments().contains(&1), "{:?}", outbox.segments());
        }
        assert!(!segment_path(dir.path(), 1).exists());
        assert_eq!(
            fs::read_to_string(dir.path().join(DELIVERED)).unwrap(),
            "100"
        );

        let (log, lines) = logged();
        let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, log).unwrap();
        assert_eq!(damage_lines(&lines), []);
        assert!(bodies(&outbox).is_empty());
        outbox.push(vec![event(4)]).unwrap();
        let next = outbox.next_batch().unwrap().unwrap();
        assert_eq!(next.entries[0].seq, 101);
    }

    /// Several tasks pushing at once: the queue is in `seq` order, and each call's items are
    /// together.
    #[test]
    fn concurrent_pushes_keep_each_call_together_in_seq_order() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Arc::new(open(dir.path()));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let outbox = outbox.clone();
                std::thread::spawn(move || {
                    for call in 0..20 {
                        let items = (0..3)
                            .map(|i| {
                                item(
                                    Kind::Event,
                                    None,
                                    &format!("{{\"t\":{t},\"c\":{call},\"i\":{i}}}"),
                                )
                            })
                            .collect();
                        outbox.push(items).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let check = |outbox: &Outbox| {
            let queue = outbox.queue();
            let seqs: Vec<u64> = queue.iter().map(|e| e.seq).collect();
            assert_eq!(seqs, (1..=480).collect::<Vec<_>>());
            let got: Vec<Value> = bodies(outbox)
                .iter()
                .map(|b| serde_json::from_str(b).unwrap())
                .collect();
            for call in got.chunks(3) {
                assert_eq!(call[0]["t"], call[2]["t"]);
                assert_eq!(call[0]["c"], call[2]["c"]);
                assert_eq!(
                    [&call[0]["i"], &call[1]["i"], &call[2]["i"]],
                    [&Value::from(0), &Value::from(1), &Value::from(2)]
                );
            }
        };
        check(&outbox);
        drop(outbox);
        check(&open(dir.path()));
    }

    #[test]
    fn a_batch_is_one_kind_within_the_count() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push((0..501).map(event).collect()).unwrap();
        outbox
            .push(
                (0..101)
                    .map(|n| item(Kind::Outcome, None, &format!("{n}")))
                    .collect(),
            )
            .unwrap();
        let counts: Vec<(Kind, usize)> = std::iter::from_fn(|| {
            let batch = outbox.next_batch().unwrap()?;
            outbox.delivered(&batch, &[]).unwrap();
            Some((batch.kind, batch.entries.len()))
        })
        .collect();
        assert_eq!(
            counts,
            [
                (Kind::Event, 500),
                (Kind::Event, 1),
                (Kind::Outcome, 100),
                (Kind::Outcome, 1)
            ]
        );
    }

    #[test]
    fn a_batch_is_split_by_size_within_eight_mebibytes() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        // Three events of 3 MiB each: two don't fit in one 8 MiB body.
        let big = |n: u32| {
            item(
                Kind::Event,
                None,
                &format!("\"{n}{}\"", "x".repeat(3 << 20)),
            )
        };
        outbox.push(vec![big(1), big(2), big(3)]).unwrap();
        let mut sizes = Vec::new();
        while let Some(batch) = outbox.next_batch().unwrap() {
            assert!(batch.body.len() <= MAX_PUSH_BODY_BYTES);
            let parsed: Value = serde_json::from_slice(&batch.body).unwrap();
            sizes.push(parsed["events"].as_array().unwrap().len());
            outbox.delivered(&batch, &[]).unwrap();
        }
        assert_eq!(sizes, [2, 1]);
    }

    #[test]
    fn an_item_too_large_for_any_push_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        let huge = item(Kind::Event, None, &"x".repeat(MAX_ITEM_BYTES + 1));
        assert!(matches!(
            outbox.push(vec![huge]),
            Err(PushError::TooLarge { .. })
        ));
        assert!(outbox.is_empty());
    }

    #[test]
    fn at_the_cap_events_are_refused_whole_and_the_rest_taken() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path(), 40, logged().0).unwrap();
        outbox.push(vec![event(1), event(2)]).unwrap();
        let scan = item(
            Kind::Scan,
            Some("s-9"),
            "{\"scan_id\":\"s-9\",\"status\":\"complete\"}",
        );
        assert!(matches!(
            outbox.push(vec![event(3), event(4), scan.clone()]),
            Err(PushError::Full)
        ));
        assert_eq!(outbox.queue().len(), 2, "nothing of a refused call is kept");
        outbox.push(vec![scan]).unwrap();
        outbox
            .push(vec![item(Kind::Outcome, None, "{\"o\":1}")])
            .unwrap();
        assert_eq!(outbox.queue().len(), 4);
        // Drained, events are taken again.
        drain(&outbox);
        outbox.push(vec![event(5)]).unwrap();
    }

    /// An event of a scan was rejected: its report goes `partial`, also after a restart.
    #[test]
    fn a_report_whose_events_were_rejected_goes_partial() {
        let dir = tempfile::tempdir().unwrap();
        {
            let outbox = open(dir.path());
            outbox
                .push(vec![
                    item(Kind::Event, Some("s-1"), "{\"id\":\"e1\"}"),
                    item(
                        Kind::Scan,
                        Some("s-1"),
                        "{\"scan_id\":\"s-1\",\"status\":\"complete\"}",
                    ),
                    item(
                        Kind::Scan,
                        Some("s-2"),
                        "{\"scan_id\":\"s-2\",\"status\":\"complete\"}",
                    ),
                ])
                .unwrap();
            let events = outbox.next_batch().unwrap().unwrap();
            outbox
                .delivered(&events, &[ScanId::try_from("s-1").unwrap()])
                .unwrap();
        }
        let outbox = open(dir.path());
        let batch = outbox.next_batch().unwrap().unwrap();
        let body: Value = serde_json::from_slice(&batch.body).unwrap();
        assert_eq!(body["scans"][0]["status"], "partial");
        assert_eq!(body["scans"][0]["error"]["code"], "invalid_field");
        assert_eq!(body["scans"][1]["status"], "complete");
        outbox.delivered(&batch, &[]).unwrap();
        assert!(outbox.lock().taints.is_empty());
    }

    /// Delivered segments are deleted; one holding a taint still needed is kept.
    #[test]
    fn delivered_segments_are_deleted_and_a_needed_taint_kept() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, logged().0).unwrap();
        outbox
            .push(vec![item(Kind::Event, Some("s-1"), "{\"id\":\"e1\"}")])
            .unwrap();
        outbox
            .push(vec![item(
                Kind::Scan,
                Some("s-1"),
                "{\"status\":\"complete\"}",
            )])
            .unwrap();
        outbox.push(vec![event(2)]).unwrap();
        let events = outbox.next_batch().unwrap().unwrap();
        outbox
            .delivered(&events, &[ScanId::try_from("s-1").unwrap()])
            .unwrap();
        // The taint lives in the active segment, and the report's segment is still pending.
        let report = outbox.next_batch().unwrap().unwrap();
        assert_eq!(report.kind, Kind::Scan);
        let before = outbox.segments();
        outbox.delivered(&report, &[]).unwrap();
        drain(&outbox);
        let after = outbox.segments();
        assert!(after.len() < before.len(), "{before:?} → {after:?}");
        assert_eq!(after, [*before.last().unwrap()]);
        for number in segment_numbers(dir.path()).unwrap() {
            assert!(after.contains(&number), "segment {number} left on disk");
        }
    }

    /// The items of `batches`' bodies, each as its JSON text.
    fn items_of(batches: &[(Kind, String)]) -> Vec<String> {
        batches
            .iter()
            .flat_map(|(kind, body)| {
                let value: Value = serde_json::from_str(body)
                    .unwrap_or_else(|e| panic!("a batch that isn't JSON ({e}): {body:?}"));
                value[kind.field()]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The error lines saying the outbox changed under the bridge.
    fn changed_lines(lines: &Lines) -> usize {
        lines
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, text)| *level == Level::Error && text.contains("changed under"))
            .count()
    }

    /// An item record, framed as `push` writes it.
    fn record(kind: Kind, seq: u64, scan: &str, body: &str) -> Vec<u8> {
        let mut payload = vec![kind.tag()];
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.extend_from_slice(&u16::try_from(scan.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(scan.as_bytes());
        payload.extend_from_slice(body.as_bytes());
        let mut framed = Vec::new();
        journal::frame(&payload, &mut framed).unwrap();
        framed
    }

    /// Appends `bytes` to segment 1, as another writer would.
    fn append_foreign(dir: &Path, bytes: &[u8]) {
        let mut file = open_append(&segment_path(dir, 1)).unwrap();
        file.write_all(bytes).unwrap();
    }

    /// QA f15d6fa/01: two copies of a bridge on one folder, each pushing in turn. Each sends
    /// only items as they were written, never another's bytes as its own, and between them
    /// nothing is lost.
    #[test]
    fn two_outboxes_on_one_folder_each_send_only_their_items_and_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (a_log, a_lines) = logged();
        let (b_log, b_lines) = logged();
        let a = Outbox::open(dir.path(), DEFAULT_CAP, a_log).unwrap();
        let b = Outbox::open(dir.path(), DEFAULT_CAP, b_log).unwrap();
        // Bodies of different lengths, so a wrong offset reads no whole item.
        let pushed = [
            (&a, r#"{"id":"a1"}"#),
            (&b, r#"{"id":"b1","n":"bb"}"#),
            (&a, r#"{"id":"a2","n":"a"}"#),
            (&b, r#"{"id":"b2"}"#),
            (&a, r#"{"id":"a3","more":[1,2,3]}"#),
        ];
        for (outbox, body) in pushed {
            outbox.push(vec![item(Kind::Event, None, body)]).unwrap();
        }
        let sent_a = items_of(&drain(&a));
        let sent_b = items_of(&drain(&b));
        let all: BTreeSet<&str> = pushed.iter().map(|(_, body)| *body).collect();
        for (sent, name) in [(&sent_a, "a"), (&sent_b, "b")] {
            for item in sent {
                assert!(
                    all.contains(item.as_str()),
                    "{name} sent {item}, never pushed"
                );
            }
        }
        let union: BTreeSet<&str> = sent_a.iter().chain(&sent_b).map(String::as_str).collect();
        assert_eq!(union, all);
        // B finds A's first item at its first push, reads again and goes to segment 2; A never
        // writes after B's bytes, so it has nothing to find.
        assert_eq!(changed_lines(&a_lines), 0, "{:?}", a_lines.lock().unwrap());
        assert_eq!(changed_lines(&b_lines), 1, "{:?}", b_lines.lock().unwrap());
    }

    /// A record appended to the active segment by another writer: the outbox finds it before
    /// its next append, reads itself again, and appends in a new segment, past every `seq` on
    /// disk; it sends its own and the other's, each whole.
    #[test]
    fn bytes_appended_under_a_running_outbox_are_found_and_nothing_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox.push(vec![event(1)]).unwrap();
        append_foreign(dir.path(), &record(Kind::Event, 77, "", r#"{"id":"x77"}"#));
        outbox.push(vec![event(2)]).unwrap();
        let sent = items_of(&drain(&outbox));
        assert_eq!(
            sent,
            [r#"{"id":"e1"}"#, r#"{"id":"x77"}"#, r#"{"id":"e2"}"#]
        );
        assert_eq!(changed_lines(&lines), 1, "{:?}", lines.lock().unwrap());
        assert!(outbox.is_empty());
        // Its next push is past every seq on disk.
        outbox.push(vec![event(3)]).unwrap();
        assert_eq!(outbox.queue()[0].seq, 79);
    }

    /// Two copies gave an event and a report one `seq`: another copy's append raced this one's,
    /// past the length check. Delivering the one never marks the other delivered, in memory or
    /// in the note a later open reads.
    #[test]
    fn a_repeated_seq_never_marks_an_undelivered_item_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let b = open(dir.path());
        b.push(vec![item(Kind::Scan, Some("s-1"), r#"{"scan_id":"s-1"}"#)])
            .unwrap();
        append_foreign(dir.path(), &record(Kind::Event, 1, "", r#"{"id":"e1"}"#));
        b.reload_after_unreadable().unwrap();
        let batch = b.next_batch().unwrap().unwrap();
        assert_eq!(batch.entries.len(), 1);
        assert_eq!(batch.entries[0].seq, 1);
        let other = if batch.kind == Kind::Scan {
            Kind::Event
        } else {
            Kind::Scan
        };
        b.delivered(&batch, &[]).unwrap();
        let waiting = b.queue();
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert_eq!((waiting[0].kind, waiting[0].seq), (other, 1));
        assert_eq!(fs::read_to_string(dir.path().join(DELIVERED)).unwrap(), "0");
        drop(b);
        let reopened = open(dir.path());
        assert!(
            reopened
                .queue()
                .iter()
                .any(|e| e.kind == other && e.seq == 1),
            "{:?}",
            reopened.queue()
        );
    }

    /// What is at an item's place but isn't its record, whole, is never sent as that item: a
    /// record that fails its check, another record whose check is good (another `seq`), or a
    /// frame of another length.
    #[test]
    fn a_record_that_fails_its_check_or_isnt_the_item_is_never_sent() {
        type Spoil = fn(&mut Vec<u8>);
        let spoils: [(&str, Spoil); 3] = [
            ("a failed check", |r| r[4] ^= 0xff),
            ("another seq, its check good", |r| {
                r[13] ^= 0x01;
                let check = journal::check(&r[12..]);
                r[4..12].copy_from_slice(&check);
            }),
            ("another length", |r| r[0] ^= 0x01),
        ];
        for (what, spoil) in spoils {
            let dir = tempfile::tempdir().unwrap();
            let (log, lines) = logged();
            let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
            outbox.push(vec![event(1)]).unwrap();
            let entry = outbox.queue()[0].clone();
            // Spoil the record in place, then a good item after it.
            let path = segment_path(dir.path(), 1);
            let mut bytes = fs::read(&path).unwrap();
            let at = usize::try_from(entry.at).unwrap();
            let mut rec = bytes[at..].to_vec();
            spoil(&mut rec);
            bytes.truncate(at);
            bytes.extend_from_slice(&rec);
            fs::write(&path, &bytes).unwrap();
            append_foreign(dir.path(), &record(Kind::Event, 9, "", r#"{"id":"x9"}"#));
            let sent = items_of(&drain(&outbox));
            assert!(
                !sent.contains(&r#"{"id":"e1"}"#.to_owned()),
                "{what}: e1 sent from a record that isn't it: {sent:?}"
            );
            // A wrong length frames nothing after it, as at open.
            if what != "another length" {
                assert!(
                    sent.contains(&r#"{"id":"x9"}"#.to_owned()),
                    "{what}: {sent:?}"
                );
            }
            assert_eq!(
                changed_lines(&lines),
                1,
                "{what}: {:?}",
                lines.lock().unwrap()
            );
        }
    }

    /// A read again never gives a `seq` again: one given to a push that failed whole, never on
    /// disk, stays used.
    #[test]
    fn a_read_again_never_moves_the_next_seq_back() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push(vec![event(1)]).unwrap();
        outbox.fail_next_append(0);
        assert!(outbox.push(vec![event(2)]).is_err());
        outbox.reload_after_unreadable().unwrap();
        outbox.push(vec![event(3)]).unwrap();
        let seqs: Vec<u64> = outbox.queue().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [1, 3]);
    }

    /// Two copies' first items: one `seq`, one length, no scan, different bodies, and an event
    /// or an outcome. Where the second copy counted its item, the first's is, whole: its own
    /// check is what tells them apart, and it sends its own, never the other's in its place.
    #[test]
    fn an_item_of_another_copy_with_its_seq_and_length_is_never_sent_as_its_own() {
        for kind in [Kind::Event, Kind::Outcome] {
            let dir = tempfile::tempdir().unwrap();
            let a = open(dir.path());
            let b = open(dir.path());
            a.push(vec![item(Kind::Event, None, r#"{"id":"a1"}"#)])
                .unwrap();
            b.push(vec![item(kind, None, r#"{"id":"b1"}"#)]).unwrap();
            let sent = drain(&b);
            let own: Vec<&(Kind, String)> = sent
                .iter()
                .filter(|(k, body)| *k == kind && body.contains(r#"{"id":"b1"}"#))
                .collect();
            assert_eq!(own.len(), 1, "{kind:?}: {sent:?}");
            assert!(
                !sent
                    .iter()
                    .any(|(k, body)| *k != Kind::Event && body.contains("a1")),
                "{kind:?}: the other's event sent as a {kind:?}: {sent:?}"
            );
        }
    }

    /// Reading again under another copy's append on its way never cuts it: once that append
    /// ends, its item is there, whole.
    #[test]
    fn a_read_again_never_cuts_another_copys_append_on_its_way() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push(vec![event(1)]).unwrap();
        let theirs = record(Kind::Event, 50, "", r#"{"id":"x50"}"#);
        let (first, rest) = theirs.split_at(theirs.len() / 2);
        append_foreign(dir.path(), first);
        let len = fs::metadata(segment_path(dir.path(), 1)).unwrap().len();
        outbox.reload_after_unreadable().unwrap();
        assert_eq!(
            fs::metadata(segment_path(dir.path(), 1)).unwrap().len(),
            len,
            "the half-written record was cut"
        );
        append_foreign(dir.path(), rest);
        outbox.reload_after_unreadable().unwrap();
        let sent = items_of(&drain(&outbox));
        assert_eq!(sent, [r#"{"id":"e1"}"#, r#"{"id":"x50"}"#]);
    }

    /// After reading again under another copy's append on its way, this copy's next push goes
    /// to a new segment, never after the half record: there the reader would frame it as damage,
    /// and both copies' items would be lost.
    #[test]
    fn after_a_read_again_over_a_half_record_the_next_push_starts_a_new_segment() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push(vec![event(1)]).unwrap();
        let theirs = record(Kind::Event, 50, "", r#"{"id":"x50"}"#);
        let (first, rest) = theirs.split_at(theirs.len() / 2);
        append_foreign(dir.path(), first);
        outbox.reload_after_unreadable().unwrap();
        outbox.push(vec![event(2)]).unwrap();
        assert_eq!(outbox.segments(), [1, 2]);
        append_foreign(dir.path(), rest);
        outbox.reload_after_unreadable().unwrap();
        let sent = items_of(&drain(&outbox));
        assert_eq!(
            sent,
            [r#"{"id":"e1"}"#, r#"{"id":"e2"}"#, r#"{"id":"x50"}"#]
        );
    }

    /// Every item waiting is still in a segment on disk, and reads back as itself.
    fn waiting_kept(outbox: &Outbox, step: &str) {
        let mut files = HashMap::new();
        for entry in outbox.queue() {
            assert!(
                outbox.read_item(&mut files, &entry).is_ok(),
                "{step}: item {} (segment {}) can't be read back",
                entry.seq,
                entry.segment
            );
        }
    }

    /// The error lines naming lost items.
    fn lost_lines(lines: &Lines) -> Vec<String> {
        lines
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, text)| *level == Level::Error && text.contains("no longer readable"))
            .map(|(_, text)| text.clone())
            .collect()
    }

    /// Spoils `entry`'s record in place, its length kept: the reader frames it as damage, and
    /// goes on.
    fn spoil_in_place(dir: &Path, entry: &Entry) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(segment_path(dir, entry.segment))
            .unwrap();
        let at = entry.at + journal::HEADER as u64 + 1;
        let mut byte = [0u8];
        File::open(segment_path(dir, entry.segment))
            .unwrap()
            .read_exact_at(&mut byte, at)
            .unwrap();
        file.write_all_at(&[byte[0] ^ 0xff], at).unwrap();
    }

    /// QA cd8ee99/01: 30 bytes that aren't a record, appended after a delivered item, with
    /// items still waiting before them. The next item goes to a new segment, where its entry
    /// says, and is sent. Compaction removes the spoiled segment once what waits in it is
    /// delivered, and later the new one; never, at any step, a segment holding an item that
    /// still waits.
    #[test]
    fn foreign_bytes_after_a_delivered_item_never_take_the_next_one() {
        let big = format!("{{\"id\":\"e3\",\"text\":\"{}\"}}", "b".repeat(400));
        let before = |outbox: &Outbox| {
            outbox.push(vec![event(1)]).unwrap();
            let a = outbox.next_batch().unwrap().unwrap();
            outbox.delivered(&a, &[]).unwrap();
            outbox.push(vec![event(2)]).unwrap();
            outbox
                .push(vec![item(Kind::Outcome, None, r#"{"o":1}"#)])
                .unwrap();
        };
        // Segments roll one byte past what segment 1 holds before the foreign bytes: never
        // before them, always at the push after B's.
        let len = {
            let probe = tempfile::tempdir().unwrap();
            before(&open(probe.path()));
            fs::metadata(segment_path(probe.path(), 1)).unwrap().len()
        };
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, len + 1, log).unwrap();
        before(&outbox);
        assert_eq!(outbox.segments(), [1]);

        append_foreign(dir.path(), b"QA-NOT-A-RECORD-QA-NOT-A-RECOR");
        waiting_kept(&outbox, "after the foreign bytes");
        outbox.push(vec![item(Kind::Event, None, &big)]).unwrap();
        waiting_kept(&outbox, "after B's push");
        let waiting: Vec<(u64, u32)> = outbox.queue().iter().map(|e| (e.seq, e.segment)).collect();
        assert_eq!(waiting, [(2, 1), (3, 1), (4, 2)]);
        let errors: Vec<String> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, _)| *level == Level::Error)
            .map(|(_, text)| text.clone())
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(&format!(
                "segment 1 ends at byte {}, where this bridge's last record ended at byte {len}",
                len + 30
            )),
            "{errors:?}"
        );

        // The spoiled segment stays while an item waits in it.
        let mut sent = Vec::new();
        let mut step = |outbox: &Outbox, what: &str| {
            let batch = outbox.next_batch().unwrap().unwrap();
            sent.extend(items_of(&[(
                batch.kind,
                String::from_utf8(batch.body.clone()).unwrap(),
            )]));
            outbox.delivered(&batch, &[]).unwrap();
            waiting_kept(outbox, what);
            segment_numbers(dir.path()).unwrap()
        };
        assert_eq!(step(&outbox, "after the event before B"), [1, 2]);
        assert_eq!(step(&outbox, "after the outcome before B"), [2]);
        assert_eq!(step(&outbox, "after B's delivery"), [2]);
        assert_eq!(outbox.segments(), [2]);

        outbox.push(vec![event(4)]).unwrap();
        waiting_kept(&outbox, "after the next push");
        assert_eq!(outbox.segments(), [2, 3]);
        assert_eq!(step(&outbox, "after the next delivery"), [3]);
        assert_eq!(
            sent,
            [
                r#"{"id":"e2"}"#.to_owned(),
                r#"{"o":1}"#.to_owned(),
                big,
                r#"{"id":"e4"}"#.to_owned()
            ]
        );
        assert!(lost_lines(&lines).is_empty());
        assert_eq!(outbox.lost(), 0);
    }

    /// Bytes over waiting records, mid-segment: each item lost is named in one line, never sent;
    /// a lost event's report goes `partial`, also after a restart; the items around them go.
    #[test]
    fn records_spoiled_under_a_running_outbox_are_named_and_their_report_goes_partial() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox
            .push(vec![
                item(Kind::Event, Some("s-1"), r#"{"id":"e1"}"#),
                item(Kind::Event, Some("s-1"), r#"{"id":"e2"}"#),
            ])
            .unwrap();
        outbox
            .push(vec![item(Kind::Outcome, None, r#"{"o":1}"#)])
            .unwrap();
        outbox
            .push(vec![item(
                Kind::Scan,
                Some("s-1"),
                r#"{"scan_id":"s-1","status":"complete"}"#,
            )])
            .unwrap();
        outbox.push(vec![event(3)]).unwrap();
        let waiting = outbox.queue();
        spoil_in_place(dir.path(), &waiting[1]);
        spoil_in_place(dir.path(), &waiting[2]);

        let first = outbox.next_batch().unwrap().unwrap();
        assert_eq!(
            items_of(&[(first.kind, String::from_utf8(first.body.clone()).unwrap())]),
            [r#"{"id":"e1"}"#]
        );
        outbox.delivered(&first, &[]).unwrap();
        assert_eq!(
            lost_lines(&lines),
            [
                "outbox: 2 items this bridge accepted are no longer readable, so never sent: seq 2 \
              (event, scan s-1), seq 3 (outcome)"
            ]
        );
        assert_eq!(outbox.lost(), 2);
        drop(outbox);

        let outbox = open(dir.path());
        let sent = drain(&outbox);
        assert_eq!(sent.len(), 2, "{sent:?}");
        let report: Value = serde_json::from_str(&sent[0].1).unwrap();
        assert_eq!(report["scans"][0]["status"], "partial");
        assert_eq!(report["scans"][0]["error"]["message"], TAINT_MESSAGE);
        assert_eq!(items_of(&sent[1..]), [r#"{"id":"e3"}"#]);
    }

    /// Past ten, the line naming the lost says how many more.
    #[test]
    fn a_loss_past_ten_names_ten_and_counts_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox.push((1..=12).map(event).collect()).unwrap();
        for entry in outbox.queue() {
            spoil_in_place(dir.path(), &entry);
        }
        assert!(outbox.next_batch().unwrap().is_none());
        let said = lost_lines(&lines);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("outbox: 12 items"), "{}", said[0]);
        assert!(
            said[0].ends_with("seq 10 (event), and 2 more"),
            "{}",
            said[0]
        );
        assert!(!said[0].contains("seq 11"), "{}", said[0]);
        assert_eq!(outbox.lost(), 12);
    }

    /// A restart after foreign bytes at the active segment's end, with nothing pushed since:
    /// open cuts them, nothing waiting is lost, and the next item lands where its entry says.
    #[test]
    fn foreign_bytes_at_the_end_are_cut_at_open_and_nothing_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let len = {
            let outbox = open(dir.path());
            outbox.push(vec![event(1)]).unwrap();
            fs::metadata(segment_path(dir.path(), 1)).unwrap().len()
        };
        append_foreign(dir.path(), b"QA-NOT-A-RECORD-QA-NOT-A-RECOR");
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        assert_eq!(
            fs::metadata(segment_path(dir.path(), 1)).unwrap().len(),
            len
        );
        outbox.push(vec![event(2)]).unwrap();
        assert_eq!(outbox.segments(), [1]);
        assert_eq!(bodies(&outbox), [r#"{"id":"e1"}"#, r#"{"id":"e2"}"#]);
        assert!(lost_lines(&lines).is_empty());
        assert_eq!(changed_lines(&lines), 0, "{:?}", lines.lock().unwrap());
        assert_eq!(outbox.lost(), 0);
    }

    /// The active segment's length that can't be read fails the push as a failed write does:
    /// nothing of it is taken, and the next push goes.
    #[test]
    fn a_length_that_cant_be_read_fails_the_push() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = open(dir.path());
        outbox.push(vec![event(1)]).unwrap();
        outbox.fail_next_stat();
        let refused = outbox.push(vec![event(2)]).unwrap_err();
        assert!(matches!(refused, PushError::Io(_)), "{refused:?}");
        assert!(
            refused
                .to_string()
                .starts_with("the outbox couldn't be written: "),
            "{refused}"
        );
        assert_eq!(bodies(&outbox), [r#"{"id":"e1"}"#]);
        outbox.push(vec![event(3)]).unwrap();
        assert_eq!(
            items_of(&drain(&outbox)),
            [r#"{"id":"e1"}"#, r#"{"id":"e3"}"#]
        );
    }

    /// Foreign bytes at the active segment's end, then the daemon rejects an event whose report
    /// waits: the taint goes to a new segment, never after the bytes, so the report goes
    /// `partial` also after a restart; the batch is marked delivered once, read again or not.
    #[test]
    fn a_taint_after_foreign_bytes_goes_to_a_new_segment_and_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox
            .push(vec![
                item(Kind::Event, Some("s-1"), r#"{"id":"e1"}"#),
                item(
                    Kind::Scan,
                    Some("s-1"),
                    r#"{"scan_id":"s-1","status":"complete"}"#,
                ),
            ])
            .unwrap();
        let events = outbox.next_batch().unwrap().unwrap();
        assert_eq!(events.kind, Kind::Event);
        append_foreign(dir.path(), b"QA-NOT-A-RECORD-QA-NOT-A-RECOR");
        outbox
            .delivered(&events, &[ScanId::try_from("s-1").unwrap()])
            .unwrap();
        assert_eq!(changed_lines(&lines), 1, "{:?}", lines.lock().unwrap());
        assert_eq!(outbox.segments(), [1, 2]);
        assert!(outbox.lock().segments[&2].taints.contains("s-1"));
        let waiting: Vec<Kind> = outbox.queue().iter().map(|e| e.kind).collect();
        assert_eq!(waiting, [Kind::Scan]);
        drop(outbox);

        let outbox = open(dir.path());
        let sent = drain(&outbox);
        assert_eq!(sent.len(), 1, "nothing sent twice: {sent:?}");
        let report: Value = serde_json::from_str(&sent[0].1).unwrap();
        assert_eq!(report["scans"][0]["status"], "partial");
        assert_eq!(report["scans"][0]["error"]["message"], TAINT_MESSAGE);
    }

    /// Losses found by two reads add up.
    #[test]
    fn losses_found_by_two_reads_add_up() {
        let dir = tempfile::tempdir().unwrap();
        let (log, lines) = logged();
        let outbox = Outbox::open(dir.path(), DEFAULT_CAP, log).unwrap();
        outbox.push((1..=2).map(event).collect()).unwrap();
        outbox
            .push(vec![item(Kind::Outcome, None, r#"{"o":1}"#)])
            .unwrap();
        for entry in &outbox.queue()[..2] {
            spoil_in_place(dir.path(), entry);
        }
        let outcome = outbox.next_batch().unwrap().unwrap();
        assert_eq!(outcome.kind, Kind::Outcome);
        outbox.delivered(&outcome, &[]).unwrap();
        assert_eq!(outbox.lost(), 2);

        outbox.push((3..=5).map(event).collect()).unwrap();
        for entry in outbox.queue() {
            spoil_in_place(dir.path(), &entry);
        }
        assert!(outbox.next_batch().unwrap().is_none());
        assert_eq!(lost_lines(&lines).len(), 2);
        assert_eq!(outbox.lost(), 5);
    }
}
