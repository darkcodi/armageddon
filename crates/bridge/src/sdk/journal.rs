//! The framing every durable store of the SDK writes: append-only records, each
//! `[len: u32 LE][check: first 8 bytes of SHA-256(payload)][payload]`.
//!
//! An append is one `write_all` and one `sync_data`. A crash while appending leaves a tail that
//! is short or fails its check, and the reader stops there: those records were never
//! acknowledged, because the append hadn't returned.
//!
//! The reader never allocates for a length over [`MAX_RECORD`]: a corrupt length is a bad
//! record, not a request for 4 GiB.

use std::io::{self, Read};

use armageddon_proto::limits::MAX_PUSH_BODY_BYTES;
use sha2::{Digest, Sha256};

/// The largest payload a record holds: a push body's worth, plus room for the record's own
/// fields.
pub(crate) const MAX_RECORD: usize = MAX_PUSH_BODY_BYTES + 4096;

/// A record's frame: its length and its check, before its payload.
pub(crate) const HEADER: usize = 12;

/// A record's check: the first 8 bytes of SHA-256 of its payload.
pub(crate) type Check = [u8; 8];

/// Appends `payload`, framed, to `out`. A payload over [`MAX_RECORD`] is refused, as the
/// reader would refuse it.
pub(crate) fn frame(payload: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    if payload.len() > MAX_RECORD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a record of {} bytes is over the limit", payload.len()),
        ));
    }
    let len = u32::try_from(payload.len()).map_err(io::Error::other)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&check(payload));
    out.extend_from_slice(payload);
    Ok(())
}

pub(crate) fn check(payload: &[u8]) -> Check {
    let digest = Sha256::digest(payload);
    let mut check = [0u8; 8];
    check.copy_from_slice(&digest[..8]);
    check
}

/// Why reading stopped before the end of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The last record is short, or the last record fails its check: an append that didn't
    /// finish.
    Torn,
    /// A length over [`MAX_RECORD`]: nothing after it can be framed.
    Unreadable,
}

/// What a read found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    /// Where the good framing ends: the length to truncate an active file to.
    pub(crate) end: u64,
    /// Where reading stopped, and why; `None` when the file ended cleanly.
    pub(crate) stopped: Option<(u64, Stop)>,
    /// Records that failed their check with more records after them: damage, skipped. Their
    /// offsets.
    pub(crate) damaged: Vec<u64>,
}

/// Reads every record of `reader`, a file of `file_len` bytes, calling `each(offset, payload)`
/// for each good one, where `offset` is where its payload starts in the file.
pub(crate) fn read(
    reader: impl Read,
    file_len: u64,
    mut each: impl FnMut(u64, Vec<u8>) -> io::Result<()>,
) -> io::Result<Scan> {
    read_records(reader, file_len, |at, _, payload| {
        each(at + HEADER as u64, payload)
    })
}

/// [`read`], calling `each(at, check, payload)` with where each good record's frame starts and
/// its check: what identifies the record, its payload whole.
pub(crate) fn read_records(
    mut reader: impl Read,
    file_len: u64,
    mut each: impl FnMut(u64, Check, Vec<u8>) -> io::Result<()>,
) -> io::Result<Scan> {
    let mut scan = Scan::default();
    let mut pos = 0u64;
    loop {
        let mut header = [0u8; HEADER];
        let got = read_up_to(&mut reader, &mut header)?;
        if got == 0 {
            scan.end = pos;
            return Ok(scan);
        }
        if got < HEADER {
            scan.end = pos;
            scan.stopped = Some((pos, Stop::Torn));
            return Ok(scan);
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&header[..4]);
        let len = u32::from_le_bytes(len_bytes);
        if len as usize > MAX_RECORD {
            scan.end = pos;
            scan.stopped = Some((pos, Stop::Unreadable));
            return Ok(scan);
        }
        let record_end = pos + (HEADER as u64) + u64::from(len);
        if record_end > file_len {
            scan.end = pos;
            scan.stopped = Some((pos, Stop::Torn));
            return Ok(scan);
        }
        let mut payload = vec![0u8; len as usize];
        if read_up_to(&mut reader, &mut payload)? < payload.len() {
            scan.end = pos;
            scan.stopped = Some((pos, Stop::Torn));
            return Ok(scan);
        }
        let found = check(&payload);
        if header[4..] != found {
            if record_end == file_len {
                scan.end = pos;
                scan.stopped = Some((pos, Stop::Torn));
                return Ok(scan);
            }
            scan.damaged.push(pos);
        } else {
            each(pos, found, payload)?;
        }
        pos = record_end;
    }
}

/// Reads until `buf` is full or the reader ends; how many bytes it read.
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(payloads: &[&[u8]]) -> (Vec<u8>, Vec<u64>) {
        let mut out = Vec::new();
        let mut ends = Vec::new();
        for payload in payloads {
            frame(payload, &mut out).unwrap();
            ends.push(out.len() as u64);
        }
        (out, ends)
    }

    fn read_all(bytes: &[u8]) -> (Vec<Vec<u8>>, Scan) {
        let mut got = Vec::new();
        let scan = read(bytes, bytes.len() as u64, |_, payload| {
            got.push(payload);
            Ok(())
        })
        .unwrap();
        (got, scan)
    }

    /// A crash may cut an append at any byte. Every record whose append returned before the cut
    /// is read back, in order, and nothing else; the good framing ends at the last whole record.
    #[test]
    fn a_journal_cut_at_every_byte_keeps_exactly_the_whole_records() {
        let payloads: Vec<Vec<u8>> = (0..6u8)
            .map(|i| vec![b'a' + i; usize::from(i) * 7])
            .collect();
        let refs: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
        let (bytes, ends) = records(&refs);
        for cut in 0..=bytes.len() {
            let (got, scan) = read_all(&bytes[..cut]);
            let whole = ends.iter().filter(|end| **end as usize <= cut).count();
            assert_eq!(got, payloads[..whole], "cut at {cut}");
            let end = if whole == 0 { 0 } else { ends[whole - 1] };
            assert_eq!(scan.end, end, "cut at {cut}");
            assert_eq!(scan.stopped.is_some(), cut as u64 != end, "cut at {cut}");
            assert!(scan.damaged.is_empty());
        }
    }

    /// A torn tail can also be a whole-length record whose bytes never all reached the disk.
    #[test]
    fn a_last_record_that_fails_its_check_is_a_torn_tail() {
        let (mut bytes, ends) = records(&[b"one", b"two"]);
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        let (got, scan) = read_all(&bytes);
        assert_eq!(got, [b"one".to_vec()]);
        assert_eq!(scan.end, ends[0]);
        assert_eq!(scan.stopped, Some((ends[0], Stop::Torn)));
    }

    /// A bad record with good records after it is damage: skipped, and the rest kept.
    #[test]
    fn a_damaged_record_in_the_middle_is_skipped() {
        let (mut bytes, ends) = records(&[b"one", b"two", b"three"]);
        let in_two = ends[0] as usize + HEADER;
        bytes[in_two] ^= 0xff;
        let (got, scan) = read_all(&bytes);
        assert_eq!(got, [b"one".to_vec(), b"three".to_vec()]);
        assert_eq!(scan.damaged, [ends[0]]);
        assert_eq!(scan.end, ends[2]);
        assert_eq!(scan.stopped, None);
    }

    /// A corrupt length is never allocated: reading stops at it.
    #[test]
    fn a_length_of_four_gigabytes_is_never_allocated() {
        let (mut bytes, ends) = records(&[b"one"]);
        bytes.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);
        bytes.extend_from_slice(b"whatever follows");
        // A reader that refuses to hand out more than the file holds, as a file does.
        let (got, scan) = read_all(&bytes);
        assert_eq!(got, [b"one".to_vec()]);
        assert_eq!(scan.stopped, Some((ends[0], Stop::Unreadable)));
        assert_eq!(scan.end, ends[0]);
    }

    /// A length under the cap that runs past the end of the file is a torn tail, and no buffer
    /// of that length is made.
    #[test]
    fn a_length_past_the_end_of_the_file_is_torn() {
        let (mut bytes, ends) = records(&[b"one"]);
        bytes.extend_from_slice(&(MAX_RECORD as u32).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);
        let (got, scan) = read_all(&bytes);
        assert_eq!(got, [b"one".to_vec()]);
        assert_eq!(scan.stopped, Some((ends[0], Stop::Torn)));
    }

    #[test]
    fn a_record_over_the_cap_is_never_written() {
        let mut out = Vec::new();
        assert!(frame(&vec![0u8; MAX_RECORD + 1], &mut out).is_err());
        assert!(out.is_empty());
    }
}
