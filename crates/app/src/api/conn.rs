//! One connection to the daemon's socket, with no async runtime (plan §3.3, spike S4): a reader
//! thread and a writer thread, each behind a bounded flume channel.
//!
//! The reader reads one line at a time, never more than [`MAX_LINE`] and one byte, parses it with
//! proto's [`ServerLine`], and queues it, replies and pushes alike, in the daemon's order: a
//! `subscribe` reply is always seen before the pushes that follow its snapshot. When the queue is
//! full the reader waits, the socket fills, and the daemon ends the subscription with `lagged`;
//! nothing here grows without bound. The writer takes lines from a queue of its own, so the UI
//! thread never waits on the socket.
//!
//! Whatever ends the connection, the reader queues one [`Event::Closed`] last, and both threads
//! end. Dropping the [`Conn`] ends it too.

use std::io::{self, BufReader, Write as _};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

use armageddon_proto::local_api::wire::{
    Incoming, LineError, MAX_LINE, ServerLine, read_line_capped,
};

/// The lines queued for the app: a few seconds of pushes at the S4 rate.
pub const INCOMING: usize = 1024;
/// The requests queued for the writer. A full queue is an error to the caller, never a wait.
pub const OUTGOING: usize = 64;
/// How long one write may wait on a daemon that doesn't read before the connection is given up.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// The read buffer kept between lines. One grown past it by a long line is let go.
const KEEP: usize = 1024 * 1024;

/// What the reader thread delivers, in the order the daemon sent it.
#[derive(Debug)]
pub enum Event {
    Line(Incoming),
    /// The connection ended; nothing comes after this.
    Closed(Why),
}

/// Why a connection ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// The daemon closed it, or the app did.
    Eof,
    /// A line longer than [`MAX_LINE`].
    TooLong,
    /// A line the app can't read: its length and what was wrong, never its text, which can hold
    /// a bridge's log.
    BadLine { len: usize, what: String },
    /// Reading failed.
    Io(io::ErrorKind),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Eof => f.write_str("closed"),
            Why::TooLong => write!(f, "a line over {MAX_LINE} bytes"),
            Why::BadLine { len, what } => write!(f, "a line of {len} bytes it can't read: {what}"),
            Why::Io(kind) => write!(f, "{kind}"),
        }
    }
}

/// Why a line couldn't be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// [`OUTGOING`] lines are waiting: the daemon isn't reading.
    #[error("the daemon isn't reading")]
    Full,
    #[error("the connection is closed")]
    Closed,
}

/// A connection. Dropping it closes the socket, and both threads end.
#[derive(Debug)]
pub struct Conn {
    outgoing: flume::Sender<Vec<u8>>,
    stream: UnixStream,
}

impl Conn {
    /// Connects to the daemon's socket.
    pub fn connect(path: &Path) -> io::Result<(Self, flume::Receiver<Event>)> {
        Self::open(UnixStream::connect(path)?, INCOMING)
    }

    /// Starts the threads on a connected stream; `capacity` bounds the lines queued for the app.
    pub fn open(stream: UnixStream, capacity: usize) -> io::Result<(Self, flume::Receiver<Event>)> {
        let started = (|| {
            stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
            let (reader, writer) = (stream.try_clone()?, stream.try_clone()?);
            let (incoming, events) = flume::bounded(capacity);
            let (outgoing, lines) = flume::bounded(OUTGOING);
            thread::Builder::new()
                .name("api-reader".into())
                .spawn(move || read_loop(reader, incoming))?;
            thread::Builder::new()
                .name("api-writer".into())
                .spawn(move || write_loop(writer, lines))?;
            Ok((outgoing, events))
        })();
        match started {
            Ok((outgoing, events)) => Ok((Self { outgoing, stream }, events)),
            Err(e) => {
                // A reader already started ends on the shut socket.
                let _ = stream.shutdown(Shutdown::Both);
                Err(e)
            }
        }
    }

    /// Queues one line, with its `\n`, for the writer.
    pub fn send(&self, line: Vec<u8>) -> Result<(), SendError> {
        self.outgoing.try_send(line).map_err(|e| match e {
            flume::TrySendError::Full(_) => SendError::Full,
            flume::TrySendError::Disconnected(_) => SendError::Closed,
        })
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn read_loop(stream: UnixStream, incoming: flume::Sender<Event>) {
    let mut reader = BufReader::with_capacity(64 * 1024, &stream);
    let mut buf = Vec::new();
    let why = loop {
        match read_line_capped(&mut reader, &mut buf, MAX_LINE) {
            Ok(true) => {}
            Ok(false) => break Why::Eof,
            Err(LineError::TooLong) => break Why::TooLong,
            Err(LineError::Io(e)) => break Why::Io(e.kind()),
        }
        let (parsed, len) = parse_and_wipe(&mut buf);
        let line = match parsed {
            Ok(line) => line,
            Err(e) => {
                let at = e.field.map(|f| format!(" at {f}")).unwrap_or_default();
                break Why::BadLine {
                    len,
                    what: format!("{}{at}", e.code),
                };
            }
        };
        if buf.capacity() > KEEP {
            buf = Vec::new();
        }
        // Waits while the queue is full; fails only when nobody listens any more.
        if incoming.send(Event::Line(line)).is_err() {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    };
    let _ = stream.shutdown(Shutdown::Both);
    let _ = incoming.send(Event::Closed(why));
}

/// Parses a line, then wipes it: a line can carry a bridge's token (`bridges.token`'s answer),
/// and the buffer outlives it. Returns the line's length too, for a line that doesn't parse.
fn parse_and_wipe(buf: &mut [u8]) -> (Result<Incoming, armageddon_proto::ItemError>, usize) {
    let parsed = ServerLine::parse(buf);
    zeroize::Zeroize::zeroize(buf);
    (parsed, buf.len())
}

fn write_loop(mut stream: UnixStream, lines: flume::Receiver<Vec<u8>>) {
    // Ends when the Conn, the one sender, is dropped.
    for line in lines.iter() {
        if stream.write_all(&line).is_err() {
            // The reader sees the end, and says so.
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader as StdBufReader, Write};
    use std::time::Instant;

    use super::*;

    fn pair(capacity: usize) -> (Conn, flume::Receiver<Event>, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (conn, events) = Conn::open(ours, capacity).unwrap();
        (conn, events, theirs)
    }

    fn next(events: &flume::Receiver<Event>) -> Event {
        events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn replies_and_pushes_come_in_the_daemons_order() {
        let (_conn, events, mut daemon) = pair(8);
        daemon
            .write_all(
                b"{\"id\":7,\"result\":{\"topic\":\"bridges\",\"seq\":412,\"snapshot\":[]}}\n\
                  {\"topic\":\"bridges\",\"seq\":413,\"data\":{\"change\":\"removed\",\"id\":\"a\"}}\n",
            )
            .unwrap();
        assert!(matches!(next(&events), Event::Line(Incoming::Reply(r)) if r.id == 7));
        assert!(matches!(next(&events), Event::Line(Incoming::Push(p)) if p.seq == 413));
        drop(daemon);
        assert!(matches!(next(&events), Event::Closed(Why::Eof)));
    }

    /// A line is wiped as soon as it is parsed: the token in `bridges.token`'s answer
    /// doesn't stay in the buffer, nor does a line that doesn't parse.
    #[test]
    fn each_line_is_wiped_once_parsed() {
        let answer =
            br#"{"id":10,"result":{"token":"armb_TESTONLYnotarealtoken0000000000000000000"}}"#;
        for line in [&answer[..], b"{not json"] {
            let mut buf = line.to_vec();
            let (_, len) = parse_and_wipe(&mut buf);
            assert_eq!(len, line.len());
            assert!(
                buf.iter().all(|&b| b == 0),
                "{:?}",
                String::from_utf8_lossy(&buf)
            );
        }
        let mut buf = answer.to_vec();
        assert!(parse_and_wipe(&mut buf).0.is_ok());
    }

    #[test]
    fn requests_go_out_as_lines() {
        let (conn, _events, daemon) = pair(8);
        conn.send(b"{\"id\":1,\"method\":\"status\"}\n".to_vec())
            .unwrap();
        let mut line = String::new();
        StdBufReader::new(daemon).read_line(&mut line).unwrap();
        assert_eq!(line, "{\"id\":1,\"method\":\"status\"}\n");
    }

    #[test]
    fn a_line_it_cant_read_closes_it_and_says_only_its_length() {
        let (_conn, events, mut daemon) = pair(8);
        daemon
            .write_all(b"{\"secret\":\"text of a bridge's log\"}\n")
            .unwrap();
        let Event::Closed(why) = next(&events) else {
            panic!("closed");
        };
        assert_eq!(
            why,
            Why::BadLine {
                len: 35,
                what: "invalid_payload".into()
            }
        );
        assert!(!why.to_string().contains("secret"));
    }

    /// Feeds `len` bytes of one unfinished line, and no more: a bounded input.
    struct Endless(usize);

    impl std::io::Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.0);
            buf[..n].fill(b'x');
            self.0 -= n;
            Ok(n)
        }
    }

    #[test]
    fn a_line_over_16_mib_closes_it() {
        let (_conn, events, daemon) = pair(8);
        let feeder = thread::spawn(move || {
            let mut daemon = daemon;
            // MAX_LINE and one: the reader stops there. A write after it may find the socket shut.
            let _ = io::copy(&mut Endless(MAX_LINE + 1), &mut daemon);
            daemon
        });
        assert!(matches!(next(&events), Event::Closed(Why::TooLong)));
        drop(feeder.join().unwrap());
    }

    /// Writes `line` until the other end stops taking it (the send timeout runs out) or 64 MiB
    /// went in, and says how much did.
    ///
    /// A socket call with a timeout fails with EINTR when a signal handler runs, whatever
    /// SA_RESTART says (signal(7)), and a test binary has handlers once any test spawns a child
    /// through tokio: an interrupted write is tried again.
    fn until_full(daemon: &mut impl Write, line: &[u8]) -> usize {
        let cap = 64 * 1024 * 1024;
        let started = Instant::now();
        let mut written = 0usize;
        while written < cap && started.elapsed() < Duration::from_secs(20) {
            match daemon.write(line) {
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    assert!(
                        matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ),
                        "{e}"
                    );
                    break;
                }
            }
        }
        written
    }

    /// A signal in the middle of filling the socket doesn't end the fill, or the test.
    #[test]
    fn an_interrupted_write_is_tried_again() {
        struct Signalled(Vec<io::Result<usize>>);
        impl Write for Signalled {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.0.remove(0)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut daemon = Signalled(vec![
            Ok(10),
            Err(io::ErrorKind::Interrupted.into()),
            Ok(10),
            Err(io::ErrorKind::WouldBlock.into()),
        ]);
        assert_eq!(until_full(&mut daemon, b"0123456789"), 20);
        assert!(daemon.0.is_empty());
    }

    #[test]
    fn a_slow_app_fills_the_socket_not_the_memory() {
        let (_conn, events, mut daemon) = pair(8);
        daemon
            .set_write_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let push =
            b"{\"topic\":\"bridges\",\"seq\":1,\"data\":{\"change\":\"removed\",\"id\":\"a\"}}\n";
        // The app reads nothing: the daemon's writes stop once the queue, the reader's buffer
        // and the socket are full, long before 64 MiB.
        let written = until_full(&mut daemon, push);
        assert!(written < 8 * 1024 * 1024, "{written} bytes went in");
        assert_eq!(events.len(), 8, "the queue holds its capacity and no more");
        // And it flows again once the app reads.
        for _ in 0..8 {
            assert!(matches!(next(&events), Event::Line(Incoming::Push(_))));
        }
        assert!(matches!(next(&events), Event::Line(Incoming::Push(_))));
    }

    #[test]
    fn dropping_it_ends_both_threads_and_closes_the_socket() {
        let (conn, events, daemon) = pair(8);
        drop(conn);
        let mut line = String::new();
        assert_eq!(StdBufReader::new(daemon).read_line(&mut line).unwrap(), 0);
        // The reader saw its socket shut.
        assert!(matches!(next(&events), Event::Closed(_)));
    }
}
