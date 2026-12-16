//! A fake daemon for pictures and trying the app by hand: it serves the local API's examples
//! (`fixtures/local_api/`) on a socket of its own, never the person's.
//!
//! ```sh
//! cargo run -p armageddon --example fake_daemon -- --socket $TMPDIR/fake/api.sock
//! ARMAGEDDON_DEV_SOCKET=$TMPDIR/fake/api.sock cargo run -p armageddon
//! ```
//!
//! `--write-cache DIR --known-at HH:MM` writes, instead, the cache the app would have kept
//! from those examples, true today at HH:MM local time, and ends: with `ARMAGEDDON_DEV_CACHE=DIR`
//! and the socket pointing at nothing, the app opens offline on it (frame `offline`).
//! `--pushes` sends each topic's example pushes, a second apart, once the app has subscribed.
//! `--binary-changed` answers hello as a daemon that refuses Decide because the app's binary
//! changed: the app's pill then offers Restart.

#![allow(clippy::unwrap_used, clippy::panic, clippy::exit)]

use std::path::PathBuf;
use std::time::Duration;

use armageddon::api::client::Data;
use armageddon::api::fake::{FakeDaemon, Goldens};
use armageddon::api::{cache, client};
use armageddon_proto::local_api::Subscribed;
use armageddon_proto::local_api::wire::Response;
use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;

fn main() {
    let mut socket: Option<PathBuf> = None;
    let mut write_cache: Option<PathBuf> = None;
    let mut known_at = Time::constant(10, 58, 0, 0);
    let mut pushes = false;
    let mut binary_changed = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => socket = args.next().map(PathBuf::from),
            "--write-cache" => write_cache = args.next().map(PathBuf::from),
            "--known-at" => {
                known_at = args
                    .next()
                    .and_then(|t| format!("{t}:00").parse().ok())
                    .unwrap_or_else(|| panic!("--known-at HH:MM"))
            }
            "--pushes" => pushes = true,
            "--binary-changed" => binary_changed = true,
            other => {
                eprintln!(
                    "fake_daemon: unknown argument {other:?} \
                     (--socket PATH [--pushes] [--binary-changed] \
                     | --write-cache DIR [--known-at HH:MM])"
                );
                std::process::exit(2);
            }
        }
    }
    let goldens = Goldens::repo().unwrap();
    if let Some(dir) = write_cache {
        let at: Timestamp = Timestamp::now()
            .to_zoned_datetime(TimeZone::system())
            .with()
            .time(known_at)
            .build()
            .unwrap()
            .timestamp();
        let data = data(&goldens);
        let path = dir.join(cache::FILE);
        cache::write(&path, &cache::encode(&data, at).unwrap()).unwrap();
        println!("{}", path.display());
        return;
    }
    let Some(socket) = socket else {
        eprintln!("fake_daemon: --socket PATH");
        std::process::exit(2);
    };
    let fake = FakeDaemon::serve_with(&socket, goldens.clone()).unwrap();
    if binary_changed {
        fake.set_hello(Response {
            id: 0,
            outcome: Ok(serde_json::json!({
                "daemon_version": env!("CARGO_PKG_VERSION"),
                "api_version": 1,
                "capabilities": ["read", "operate"],
                "decide_refused": "binary_changed",
            })),
        });
    }
    println!("serving {}", socket.display());
    if pushes {
        for topic in ["bridges", "coverage"] {
            fake.wait(|r| {
                r.iter()
                    .any(|r| r.method == "subscribe" && r.params["topic"] == topic)
            });
            for line in goldens.pushes(topic) {
                std::thread::sleep(Duration::from_secs(1));
                let _ = fake.send(&line);
            }
        }
    }
    loop {
        std::thread::park();
    }
}

/// The examples' bridges and coverage, as the client keeps them.
fn data(goldens: &Goldens) -> Data {
    let snapshot = |topic: &str| -> Subscribed { goldens.snapshot(topic).unwrap().clone() };
    let bridges = snapshot("bridges");
    let coverage = snapshot("coverage");
    client::Data {
        bridges: serde_json::from_value(bridges.snapshot).unwrap(),
        coverage: serde_json::from_value(coverage.snapshot).unwrap(),
        logs: Default::default(),
    }
}
