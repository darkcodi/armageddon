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
//! `--first-run` starts with no registered tools and remembers completion for this run.
//! `--binary-changed` answers hello as a daemon that refuses Decide because the app's binary
//! changed: the app's pill then offers Restart.
//! `--confluence` keeps Confluence's settings (`fixtures/app/settings/confluence.json`) as they
//! are saved: a base URL that isn't https:// is refused under its field, a stale revision is a
//! conflict, and once it has a base URL and a token it connects, and goes back to needing its
//! settings when either goes.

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
    let mut first_run = false;
    let mut binary_changed = false;
    let mut confluence = false;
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
            "--first-run" => first_run = true,
            "--binary-changed" => binary_changed = true,
            "--confluence" => confluence = true,
            other => {
                eprintln!(
                    "fake_daemon: unknown argument {other:?} \
                     (--socket PATH [--pushes] [--first-run] [--binary-changed] [--confluence] \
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
    if first_run {
        setup(&fake);
    }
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
    if confluence {
        confluence::serve(&fake, &goldens);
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

fn setup(fake: &FakeDaemon) {
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let mut status = serde_json::from_str::<Value>(include_str!(
        "../../../fixtures/local_api/methods/status.json"
    ))
    .unwrap()["response"]["result"]
        .take();
    status["events"] = json!(0);
    for key in ["bridges", "scopes"] {
        for count in status[key].as_object_mut().unwrap().values_mut() {
            *count = json!(0);
        }
    }
    let done = Arc::new(AtomicBool::new(false));
    let read = done.clone();
    fake.handle("status", move |r| {
        let mut status = status.clone();
        if read.load(Ordering::SeqCst) {
            status["first_run_done_at"] = json!("2026-12-15T11:24:00Z");
        }
        Some((Response::ok(r.id, &status).ok()?, vec![]))
    });
    fake.handle("first_run.done", move |r| {
        done.store(true, Ordering::SeqCst);
        Some((Response::ok(r.id, &json!({})).ok()?, vec![]))
    });
    fake.handle("subscribe", |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(r.id, &json!({"topic":"bridges","seq":1,"snapshot":[]})).ok()?,
            vec![],
        ))
    });
    fake.answer_with(
        "bridges.list",
        Response::ok(0, &json!({"bridges":[]})).unwrap(),
    );
    fake.answer_with(
        "autonomy.get",
        Response::ok(0, &json!({"kinds":[],"overrides":[],"revision":"r1"})).unwrap(),
    );
}

/// The examples' bridges and coverage, as the client keeps them.
fn data(goldens: &Goldens) -> Data {
    let snapshot = |topic: &str| -> Subscribed { goldens.snapshot(topic).unwrap().clone() };
    let bridges = snapshot("bridges");
    let coverage = snapshot("coverage");
    client::Data {
        bridges: serde_json::from_value(bridges.snapshot).unwrap(),
        coverage: serde_json::from_value(coverage.snapshot).unwrap(),
        ..Default::default()
    }
}

/// Confluence's settings, kept as they are saved (`--confluence`).
mod confluence {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    use armageddon::api::fake::{FakeDaemon, Goldens};
    use armageddon_proto::local_api::wire::{Response, encode_line};
    use serde_json::{Map, Value, json};

    struct Kept {
        revision: u64,
        values: Map<String, Value>,
        secrets: BTreeSet<String>,
        /// The bridges topic's last seq: its example snapshot is at 412.
        seq: u64,
        /// Confluence as the bridges topic last showed it.
        bridge: Value,
        schema: Value,
    }

    pub fn serve(fake: &FakeDaemon, goldens: &Goldens) {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/app/settings/confluence.json"
        );
        let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let snapshot = &goldens.snapshot("bridges").unwrap().snapshot;
        let bridge = snapshot
            .as_array()
            .and_then(|b| b.iter().find(|b| b["id"] == "confluence"))
            .cloned()
            .unwrap();
        let kept = Arc::new(Mutex::new(Kept {
            revision: bridge["settings_revision"]
                .as_str()
                .and_then(|r| r.parse().ok())
                .unwrap_or(1),
            values: file["settings"]["values"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            secrets: BTreeSet::new(),
            seq: 412,
            bridge,
            schema: file["schema"].clone(),
        }));
        let get = kept.clone();
        fake.handle("bridges.settings_get", move |request| {
            if request.params["id"] != "confluence" {
                return None;
            }
            let kept = get.lock().unwrap();
            let result = json!({
                "settings": {"revision": kept.revision.to_string(), "values": kept.values,
                    "secrets_set": kept.secrets},
                "schema": kept.schema,
            });
            Some((answer(json!({"result": result})), Vec::new()))
        });
        fake.handle("bridges.settings_put", move |request| {
            if request.params["id"] != "confluence" {
                return None;
            }
            let mut kept = kept.lock().unwrap();
            let put = &request.params["put"];
            let now = kept.revision.to_string();
            if put["base_revision"].as_str() != Some(now.as_str()) {
                let error = json!({"code": "conflict",
                    "message": format!("the settings changed since {}", put["base_revision"]),
                    "revision": kept.revision.to_string()});
                return Some((answer(json!({"error": error})), Vec::new()));
            }
            let values = put["values"].as_object().cloned().unwrap_or_default();
            let url = values
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if !url.is_empty() && !url.starts_with("https://") {
                let error = json!({"code": "invalid_settings",
                    "message": "the bridge refused the settings",
                    "problems": [{"path": "base_url",
                        "message": "Confluence answers on https:// only"}]});
                return Some((answer(json!({"error": error})), Vec::new()));
            }
            kept.revision += 1;
            kept.values = values;
            if let Some(secrets) = put["secrets"].as_object() {
                for (name, value) in secrets {
                    if value.is_string() {
                        kept.secrets.insert(name.clone());
                    } else {
                        kept.secrets.remove(name);
                    }
                }
            }
            let push = kept.changed(!url.is_empty());
            let result = json!({"revision": kept.revision.to_string(), "restart_required": false});
            Some((answer(json!({"result": result})), vec![push]))
        });
    }

    impl Kept {
        /// The bridges topic's push for Confluence now: connected with a base URL and a token,
        /// else needing its settings.
        fn changed(&mut self, has_url: bool) -> Vec<u8> {
            let now = jiff::Timestamp::now().to_string();
            let token = self.secrets.contains("token");
            self.bridge["settings_revision"] = json!(self.revision.to_string());
            self.bridge["status"] = match (has_url, token) {
                (true, true) => json!({"state": "ok", "since": now}),
                (false, true) => json!({"state": "needs_settings", "since": now,
                    "message": "Needs a base URL"}),
                (true, false) => json!({"state": "needs_settings", "since": now,
                    "message": "Needs a token"}),
                (false, false) => json!({"state": "needs_settings", "since": now,
                    "message": "Needs a base URL and a token"}),
            };
            if has_url && token {
                self.bridge["hello"]["account"] =
                    json!({"id": "557058:zed", "name": "zzz", "display_name": "Zed"});
            }
            self.seq += 1;
            let push = json!({"topic": "bridges", "seq": self.seq,
                "data": {"change": "changed", "bridge": self.bridge}});
            encode_line(&push).unwrap()
        }
    }

    fn answer(outcome: Value) -> Response {
        let mut line = outcome;
        line["id"] = json!(0);
        serde_json::from_value(line).unwrap()
    }
}
