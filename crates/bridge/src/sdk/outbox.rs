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
pub(crate) const TAINT_MESSAGE: &str = "the daemon rejected events of this scan";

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

/// A waiting item: where its body is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
    pub(crate) scan: Option<ScanId>,
    segment: u32,
    offset: u64,
    len: u32,
}

/// A batch ready to push: the items it holds, in order, and its body.
#[derive(Debug)]
pub(crate) struct Batch {
    pub(crate) kind: Kind,
    pub(crate) entries: Vec<Entry>,
    pub(crate) body: Vec<u8>,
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
        for &number in &numbers {
            let path = segment_path(dir, number);
            let file = File::open(&path)?;
            let file_len = file.metadata()?.len();
            let mut segment = Segment::default();
            let mut unparsable = Vec::new();
            let scan = journal::read(BufReader::new(file), file_len, |offset, payload| {
                match parse_record(number, offset, &payload) {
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
                    None => unparsable.push(offset),
                }
                Ok(())
            })?;
            let name = path.display();
            for offset in scan.damaged.iter().chain(&unparsable) {
                log.error(format!(
                    "outbox: {name} is damaged at byte {offset}: one record lost, the rest kept"
                ));
            }
            if number == last {
                if let Some((at, why)) = scan.stopped {
                    let cut = file_len - at;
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
                        "outbox: {name} is damaged at byte {at}: the {rest} bytes from there are \
                         lost, the records before it kept"
                    )),
                }
            }
            segments.insert(number, segment);
        }

        queue.sort_by_key(|entry| entry.seq);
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
        let next_seq = max_seq.max(delivered) + 1;
        let file = if active_len == 0 {
            // A crash while the segment was being made cut off its floor: it starts again.
            let file = create_segment(dir, last, next_seq)?;
            active_len = file.metadata()?.len();
            file
        } else {
            open_append(&segment_path(dir, last))?
        };
        let outbox = Self {
            dir: dir.to_owned(),
            cap,
            segment_bytes,
            log,
            inner: Mutex::new(Inner {
                segments,
                active: last,
                file,
                active_len,
                spoiled: false,
                #[cfg(test)]
                fault: None,
                queue: queue.into(),
                next_seq,
                delivered,
                taints,
                pending_bytes,
            }),
        };
        {
            let mut inner = outbox.lock();
            outbox.compact(&mut inner)?;
        }
        Ok(outbox)
    }

    #[cfg(test)]
    fn fail_next_append(&self, written: usize) {
        self.lock().fault = Some(Fault { written });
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
            let body_at = inner.active_len + start + 12 + 11 + u64::from(scan_len);
            entries.push(Entry {
                seq,
                kind: item.kind,
                scan: item.scan,
                segment: inner.active,
                offset: body_at,
                len: u32::try_from(item.body.len()).map_err(io::Error::other)?,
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

    /// The next batch: the longest run of one kind at the head of the queue, within SPEC §18's
    /// count and its 8 MiB body. A report whose scan is tainted goes as `partial`.
    pub(crate) fn next_batch(&self) -> io::Result<Option<Batch>> {
        let (candidates, taints) = {
            let inner = self.lock();
            let Some(kind) = inner.queue.front().map(|e| e.kind) else {
                return Ok(None);
            };
            let candidates: Vec<Entry> = inner
                .queue
                .iter()
                .take_while(|e| e.kind == kind)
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
            return Ok(None);
        };

        let open = format!("{{\"{}\":[", kind.field());
        let mut body = open.clone().into_bytes();
        let mut entries = Vec::new();
        let mut files: HashMap<u32, File> = HashMap::new();
        for entry in candidates {
            let mut item = self.read_body(&mut files, &entry)?;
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
        Ok(Some(Batch {
            kind,
            entries,
            body,
        }))
    }

    fn read_body(&self, files: &mut HashMap<u32, File>, entry: &Entry) -> io::Result<Vec<u8>> {
        let file = match files.entry(entry.segment) {
            std::collections::hash_map::Entry::Occupied(file) => file.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(File::open(segment_path(&self.dir, entry.segment))?)
            }
        };
        let mut body = vec![0u8; entry.len as usize];
        file.read_exact_at(&mut body, entry.offset)?;
        Ok(body)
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
        if !new_taints.is_empty() {
            let mut buffer = Vec::new();
            for scan in &new_taints {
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
            self.roll_if_needed(&mut inner)
                .and_then(|()| self.append(&mut inner, &buffer))
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("the rejected scans can't be noted ({e}); the batch goes again"),
                    )
                })?;
            let active = inner.active;
            if let Some(segment) = inner.segments.get_mut(&active) {
                segment.taints.extend(new_taints.iter().cloned());
            }
            inner.taints.extend(new_taints);
        }

        while inner.queue.front().is_some_and(|e| e.seq <= last) {
            let Some(entry) = inner.queue.pop_front() else {
                break;
            };
            inner.pending_bytes -= u64::from(entry.len);
            if entry.kind == Kind::Scan
                && let Some(scan) = &entry.scan
            {
                inner.taints.remove(scan);
            }
        }
        inner.delivered = last;
        if let Err(e) = write_lightly(&self.dir.join(DELIVERED), last.to_string().as_bytes()) {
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

fn parse_record(segment: u32, offset: u64, payload: &[u8]) -> Option<Record> {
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
        offset: offset + 11 + scan_len as u64,
        len: u32::try_from(body_len).ok()?,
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
            let body = outbox.read_body(&mut files, &entry).unwrap();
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

    /// A bad record before the last segment's tail is damage: logged as an error, and every
    /// other record kept.
    #[test]
    fn a_damaged_record_in_an_earlier_segment_is_logged_and_the_rest_kept() {
        let dir = tempfile::tempdir().unwrap();
        {
            let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, logged().0).unwrap();
            for n in 1..=3 {
                outbox.push(vec![event(n)]).unwrap();
            }
            assert!(outbox.segments().len() >= 2, "{:?}", outbox.segments());
        }
        // Damage the first record of the first segment (a byte of its body).
        let first = segment_path(dir.path(), 1);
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

        let (log, lines) = logged();
        let outbox = Outbox::open_with(dir.path(), DEFAULT_CAP, 64, log).unwrap();
        let got = bodies(&outbox);
        assert!(!got.contains(&"{\"id\":\"e1\"}".to_owned()), "{got:?}");
        for kept in ["{\"id\":\"e2\"}", "{\"id\":\"e3\"}", "{\"id\":\"e100\"}"] {
            assert!(got.contains(&kept.to_owned()), "{kept} lost: {got:?}");
        }
        let lines = lines.lock().unwrap();
        assert!(
            lines
                .iter()
                .any(|(level, text)| *level == Level::Error && text.contains("damaged")),
            "{lines:?}"
        );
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
}
