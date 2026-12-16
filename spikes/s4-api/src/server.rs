//! The stand-in daemon's API server (tokio).
//!
//! Per connection: a reader task that parses requests, and a writer task that owns
//! the socket's write half and drains a bounded queue. Pushes for a topic go through
//! one `broadcast` channel, serialised once and shared by every subscriber. A
//! subscriber more than `lag_capacity` pushes behind gets a `lagged` push and its
//! subscription ends, so a slow or stuck client costs bounded memory.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};

use crate::peer::{self, Expected, Kind, Peer};
use crate::wire::{API_VERSION, LAGGED_TOPIC, MAX_LINE, Request, RpcError, ServerLine};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckAt {
    /// Check the peer as soon as the connection is accepted (the recommendation).
    Accept,
    /// Check it only when the client says hello (to show the exec race).
    Hello,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub socket: PathBuf,
    pub lag_capacity: usize,
    pub check_at: CheckAt,
    /// Sleep this long between accept and the check (to show the exec race).
    pub check_delay: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Rate {
    per_sec: u64,
    payload: usize,
}

struct State {
    expected: Expected,
    my_uid: u32,
    bench: broadcast::Sender<Arc<str>>,
    bench_seq: Arc<AtomicU64>,
    rate: watch::Sender<Rate>,
    cfg: Config,
}

/// Binds the socket, refusing to take over a live daemon's.
pub async fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if path.exists() {
        match UnixStream::connect(path).await {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another daemon is serving this socket",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(path)?,
            Err(e) => return Err(e),
        }
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub async fn serve(listener: UnixListener, cfg: Config) -> io::Result<()> {
    let (bench, _) = broadcast::channel(cfg.lag_capacity);
    let (rate, rate_rx) = watch::channel(Rate {
        per_sec: 0,
        payload: 0,
    });
    // SAFETY: getuid has no preconditions and can't fail.
    let my_uid = unsafe { libc::getuid() };
    let state = Arc::new(State {
        expected: Expected::siblings()?,
        my_uid,
        bench: bench.clone(),
        bench_seq: Arc::new(AtomicU64::new(0)),
        rate,
        cfg,
    });
    tokio::spawn(generate(bench, state.bench_seq.clone(), rate_rx));

    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(stream, state).await {
                eprintln!("connection: {e}");
            }
        });
    }
}

fn caps(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::App => &["read", "operate", "decide"],
        Kind::Armctl => &["read", "operate"],
        Kind::Other => &["read"],
    }
}

fn line(v: &ServerLine) -> Arc<str> {
    let mut s = serde_json::to_string(v).unwrap_or_default();
    s.push('\n');
    s.into()
}

fn ok(id: u64, result: Value) -> Arc<str> {
    line(&ServerLine {
        id: Some(id),
        result: Some(result),
        ..Default::default()
    })
}

fn err(id: u64, code: &str, message: &str) -> Arc<str> {
    line(&ServerLine {
        id: Some(id),
        error: Some(RpcError {
            code: code.into(),
            message: message.into(),
        }),
        ..Default::default()
    })
}

async fn connection(stream: UnixStream, state: Arc<State>) -> io::Result<()> {
    let mut peer: Option<Peer> = None;
    if state.cfg.check_at == CheckAt::Accept {
        if !state.cfg.check_delay.is_zero() {
            tokio::time::sleep(state.cfg.check_delay).await;
        }
        let p = peer::check(stream.as_raw_fd(), &state.expected)?;
        if p.uid != state.my_uid {
            return Ok(()); // another user: refuse
        }
        peer = Some(p);
    }

    let (rd, wr) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Arc<str>>(256);

    let writer = tokio::spawn(async move {
        let mut w = BufWriter::with_capacity(64 * 1024, wr);
        while let Some(l) = out_rx.recv().await {
            w.write_all(l.as_bytes()).await?;
            while let Ok(l) = out_rx.try_recv() {
                w.write_all(l.as_bytes()).await?;
            }
            w.flush().await?;
        }
        io::Result::Ok(())
    });

    let mut rd = BufReader::with_capacity(64 * 1024, rd);
    let mut buf = Vec::new();
    let mut sub: Option<tokio::task::JoinHandle<()>> = None;
    let result = loop {
        match read_line_capped(&mut rd, &mut buf, MAX_LINE).await {
            Ok(false) => break Ok(()),
            Ok(true) => {}
            Err(e) => break Err(e),
        }
        let req: Request = match serde_json::from_slice(&buf) {
            Ok(r) => r,
            Err(e) => {
                // No id to answer: the connection is broken.
                break Err(io::Error::new(io::ErrorKind::InvalidData, e));
            }
        };
        let reply = match req.method.as_str() {
            "hello" => {
                if peer.is_none() {
                    let p = peer::check(rd.get_ref().as_ref().as_raw_fd(), &state.expected)?;
                    if p.uid != state.my_uid {
                        break Ok(());
                    }
                    peer = Some(p);
                }
                let kind = peer.as_ref().map_or(Kind::Other, Peer::kind);
                ok(
                    req.id,
                    json!({ "api": API_VERSION, "caps": caps(kind), "peer": peer, "daemon_pid": std::process::id() }),
                )
            }
            "ping" => ok(req.id, json!("pong")),
            "subscribe" => {
                if let Some(h) = sub.take() {
                    h.abort();
                }
                let rx = state.bench.subscribe();
                let seq = state.bench_seq.load(Ordering::SeqCst);
                sub = Some(tokio::spawn(forward(rx, out_tx.clone())));
                ok(req.id, json!({ "seq": seq, "snapshot": [] }))
            }
            "bench.rate" => {
                let per_sec = req.params.get("rate").and_then(Value::as_u64).unwrap_or(0);
                let payload = req
                    .params
                    .get("payload")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                state.rate.send_replace(Rate {
                    per_sec,
                    payload: usize::try_from(payload).unwrap_or(0),
                });
                ok(req.id, json!(null))
            }
            "decide" => {
                let kind = peer.as_ref().map_or(Kind::Other, Peer::kind);
                if caps(kind).contains(&"decide") {
                    ok(req.id, json!({ "decided": true }))
                } else {
                    err(req.id, "forbidden", "decide is for the app")
                }
            }
            _ => err(req.id, "unknown_method", &req.method),
        };
        if out_tx.send(reply).await.is_err() {
            break Ok(());
        }
    };
    if let Some(h) = sub {
        h.abort();
    }
    drop(out_tx);
    let _ = writer.await;
    result
}

async fn forward(mut rx: broadcast::Receiver<Arc<str>>, out: mpsc::Sender<Arc<str>>) {
    loop {
        match rx.recv().await {
            Ok(l) => {
                if out.send(l).await.is_err() {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(missed)) => {
                let l = line(&ServerLine {
                    topic: Some(LAGGED_TOPIC.into()),
                    seq: Some(0),
                    data: Some(json!({ "topic": "bench", "missed": missed })),
                    ..Default::default()
                });
                let _ = out.send(l).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Emits `rate` pushes a second on the `bench` topic, paced every millisecond.
async fn generate(
    tx: broadcast::Sender<Arc<str>>,
    seq: Arc<AtomicU64>,
    mut rate: watch::Receiver<Rate>,
) {
    let mut tick = tokio::time::interval(Duration::from_millis(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut started = tokio::time::Instant::now();
    let mut sent: u64 = 0;
    let mut current = *rate.borrow();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = rate.changed() => {
                if changed.is_err() { return; }
                current = *rate.borrow();
                started = tokio::time::Instant::now();
                sent = 0;
                continue;
            }
        }
        if current.per_sec == 0 {
            continue;
        }
        let due = (started.elapsed().as_secs_f64() * current.per_sec as f64) as u64;
        let pad = "x".repeat(current.payload);
        while sent < due {
            sent += 1;
            let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let l = line(&ServerLine {
                topic: Some("bench".into()),
                seq: Some(n),
                data: Some(json!({ "sent_ns": now.as_nanos() as u64, "pad": pad })),
                ..Default::default()
            });
            // No subscribers is fine.
            let _ = tx.send(l);
        }
    }
}

/// The async twin of [`crate::wire::read_line_capped`].
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> io::Result<bool> {
    buf.clear();
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return if buf.is_empty() {
                Ok(false)
            } else {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "line cut off"))
            };
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if buf.len() + take > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "line over 16 MiB",
            ));
        }
        buf.extend_from_slice(&chunk[..take]);
        r.consume(if done { take + 1 } else { take });
        if done {
            return Ok(true);
        }
    }
}
