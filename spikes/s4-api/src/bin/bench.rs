//! Measures the push path the app will use: daemon → socket → reader thread →
//! flume → a frame loop that drains once per frame.
//!
//! bench --socket PATH [--secs N] [--fps N] [--capacity N] [--stall]
//!
//! The frame loop stands in for GPUI: it wakes every 1/fps s and drains with
//! `try_iter`. Latency is from the daemon stamping a push to the frame that drained
//! it, so it includes up to one frame of waiting.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use s4_api::client::{Client, Incoming};
use s4_api::{arg, flag};
use serde_json::{Value, json};

fn main() -> std::io::Result<()> {
    let socket = PathBuf::from(arg("--socket").ok_or_else(|| std::io::Error::other("--socket"))?);
    let secs: u64 = arg("--secs").and_then(|s| s.parse().ok()).unwrap_or(10);
    let fps: u64 = arg("--fps").and_then(|s| s.parse().ok()).unwrap_or(120);
    let capacity: usize = arg("--capacity")
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096);

    let (client, incoming) = Client::connect(&socket, capacity)?;
    let client = Arc::new(client);
    let hello = call(&client, "hello", Value::Null)?;
    let daemon_pid = hello.get("daemon_pid").and_then(Value::as_u64).unwrap_or(0);
    println!("hello: caps {}", hello["caps"]);

    if flag("--stall") {
        return stall(&client, &incoming, daemon_pid);
    }

    let runs: Vec<(u64, usize)> = match arg("--runs") {
        Some(s) => s
            .split(',')
            .filter_map(|r| {
                let (a, b) = r.split_once('x')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            })
            .collect(),
        None => vec![(50, 1024), (50, 16384), (1000, 1024), (1000, 16384)],
    };
    println!(
        "{:>7} {:>7} {:>8} {:>6} {:>6} {:>8} {:>8} {:>8} {:>9} {:>9} {:>9} {:>9} {:>10}",
        "rate",
        "bytes",
        "got",
        "gaps",
        "lagged",
        "p50 ms",
        "p99 ms",
        "max ms",
        "max/frame",
        "max depth",
        "cli cpu%",
        "dmn cpu%",
        "ping p99 ms"
    );
    for (rate, payload) in runs {
        run(&client, &incoming, daemon_pid, rate, payload, secs, fps)?;
    }
    Ok(())
}

fn call(client: &Client, method: &str, params: Value) -> std::io::Result<Value> {
    match client
        .request(method, params)?
        .recv_timeout(Duration::from_secs(5))
    {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(std::io::Error::other(format!("{}: {}", e.code, e.message))),
        Err(e) => Err(std::io::Error::other(e.to_string())),
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// CPU seconds used by this process, all threads.
fn self_cpu() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is valid for writes.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    t(ru.ru_utime) + t(ru.ru_stime)
}

/// CPU seconds used by another process (Linux).
fn proc_cpu(pid: u64) -> f64 {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return 0.0;
    };
    let Some(after) = stat.rsplit_once(')').map(|(_, a)| a) else {
        return 0.0;
    };
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    // SAFETY: sysconf has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    (ticks(11) + ticks(12)) / hz
}

fn rss_kib(pid: u64) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        })
        .unwrap_or(0)
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

#[allow(clippy::too_many_arguments)]
fn run(
    client: &Arc<Client>,
    incoming: &flume::Receiver<Incoming>,
    daemon_pid: u64,
    rate: u64,
    payload: usize,
    secs: u64,
    fps: u64,
) -> std::io::Result<()> {
    let sub = call(client, "subscribe", json!({ "topic": "bench" }))?;
    let mut last_seq = sub.get("seq").and_then(Value::as_u64).unwrap_or(0);

    // Pings from another thread while the pushes flow: request latency under load.
    let stop = Arc::new(AtomicBool::new(false));
    let pinger = {
        let (client, stop) = (client.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut rtts = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                if call(&client, "ping", Value::Null).is_ok() {
                    rtts.push(t.elapsed().as_secs_f64() * 1e3);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            rtts
        })
    };

    let (cpu0, dcpu0) = (self_cpu(), proc_cpu(daemon_pid));
    call(
        client,
        "bench.rate",
        json!({ "rate": rate, "payload": payload }),
    )?;
    let frame = Duration::from_nanos(1_000_000_000 / fps);
    let start = Instant::now();
    let mut next = start + frame;
    let (mut got, mut gaps, mut lagged, mut max_frame, mut max_depth) =
        (0u64, 0u64, 0u64, 0usize, 0usize);
    let mut lat = Vec::new();
    let end = start + Duration::from_secs(secs);
    let mut stopping = false;
    loop {
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        next += frame;
        if !stopping && Instant::now() >= end {
            call(client, "bench.rate", json!({ "rate": 0, "payload": 0 }))?;
            stopping = true;
        }
        max_depth = max_depth.max(incoming.len());
        let t = now_ns();
        let mut n = 0;
        for item in incoming.try_iter() {
            n += 1;
            match item {
                Incoming::Push { seq, data, .. } => {
                    got += 1;
                    if seq > last_seq + 1 {
                        gaps += seq - last_seq - 1;
                    }
                    last_seq = last_seq.max(seq);
                    let sent = data.get("sent_ns").and_then(Value::as_u64).unwrap_or(t);
                    lat.push(t.saturating_sub(sent) as f64 / 1e6);
                }
                Incoming::Lagged { missed, .. } => {
                    lagged += missed;
                    let sub = call(client, "subscribe", json!({ "topic": "bench" }))?;
                    last_seq = sub.get("seq").and_then(Value::as_u64).unwrap_or(last_seq);
                }
                Incoming::Disconnected(why) => return Err(std::io::Error::other(why)),
            }
        }
        max_frame = max_frame.max(n);
        if stopping && n == 0 && Instant::now() > end + Duration::from_millis(300) {
            break;
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let (cpu, dcpu) = (self_cpu() - cpu0, proc_cpu(daemon_pid) - dcpu0);
    stop.store(true, Ordering::Relaxed);
    let mut rtts = pinger.join().unwrap_or_default();
    // The pinger runs in this process: its share is in `cpu`, a small overhead.
    lat.sort_by(f64::total_cmp);
    rtts.sort_by(f64::total_cmp);
    println!(
        "{:>7} {:>7} {:>8} {:>6} {:>6} {:>8.2} {:>8.2} {:>8.2} {:>9} {:>9} {:>9.1} {:>9.1} {:>10.2}",
        rate,
        payload,
        got,
        gaps,
        lagged,
        pct(&lat, 0.5),
        pct(&lat, 0.99),
        pct(&lat, 1.0),
        max_frame,
        max_depth,
        cpu / wall * 100.0,
        dcpu / wall * 100.0,
        pct(&rtts, 0.99)
    );
    Ok(())
}

/// The client stops draining for 12 s at 1,000/s: the daemon must lag it out with
/// bounded memory, and the client must see `Lagged`, not a silent gap.
fn stall(
    client: &Arc<Client>,
    incoming: &flume::Receiver<Incoming>,
    daemon_pid: u64,
) -> std::io::Result<()> {
    call(client, "subscribe", json!({ "topic": "bench" }))?;
    let rss0 = rss_kib(daemon_pid);
    call(
        client,
        "bench.rate",
        json!({ "rate": 1000, "payload": 1024 }),
    )?;
    let mut peak = rss0;
    for _ in 0..12 {
        std::thread::sleep(Duration::from_secs(1));
        peak = peak.max(rss_kib(daemon_pid));
    }
    println!(
        "stalled 12 s: queued in client {}, daemon RSS {rss0} → peak {peak} KiB",
        incoming.len()
    );
    let (mut pushes, mut lagged) = (0u64, None);
    for item in incoming.try_iter() {
        match item {
            Incoming::Push { .. } => pushes += 1,
            Incoming::Lagged { missed, .. } => lagged = Some(missed),
            Incoming::Disconnected(w) => return Err(std::io::Error::other(w)),
        }
    }
    println!("drained {pushes} pushes, then lagged: {lagged:?}");
    let sub = call(client, "subscribe", json!({ "topic": "bench" }))?;
    println!("resubscribed at seq {}", sub["seq"]);
    std::thread::sleep(Duration::from_secs(1));
    let after = incoming
        .try_iter()
        .filter(|i| matches!(i, Incoming::Push { .. }))
        .count();
    println!("1 s after resubscribing: {after} pushes");
    call(client, "bench.rate", json!({ "rate": 0, "payload": 0 }))?;
    Ok(())
}
