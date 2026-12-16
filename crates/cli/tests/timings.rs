//! Each local API method's time on an idle daemon, as a client sees it: a daemon in-process
//! (secrets in memory), the mock bridge playing Slack as a command bridge, and a URL bridge.
//! Not a check: run it to see the numbers.
//!
//! `cargo test -p armctl --test timings -- --ignored --nocapture`

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_core::secrets::MemorySecrets;
use armageddond::daemon::{Config, Daemon, Tuning};
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

struct Api {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Api {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        Self {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            next: 1,
        }
    }

    /// The answer line, and how long it took.
    fn call(&mut self, method: &str, params: &Value) -> (Value, Duration) {
        let id = self.next;
        self.next += 1;
        let mut line =
            serde_json::to_vec(&json!({"id": id, "method": method, "params": params})).unwrap();
        line.push(b'\n');
        let started = Instant::now();
        self.writer.write_all(&line).unwrap();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == id {
                return (value, started.elapsed());
            }
        }
    }

    fn ok(&mut self, method: &str, params: &Value) -> (Value, Duration) {
        let (answer, took) = self.call(method, params);
        match answer.get("result") {
            Some(result) => (result.clone(), took),
            None => panic!("{method}: {answer}"),
        }
    }
}

fn micros(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize].as_micros();
    format!(
        "{:>7} {:>7} {:>7} {:>4}",
        at(0.5),
        at(0.95),
        times.last().unwrap().as_micros(),
        times.len()
    )
}

#[test]
#[ignore = "prints timings; not a check"]
fn each_method_s_time_on_an_idle_daemon() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let running = runtime
        .block_on(Daemon::start(Config {
            data_dir: root.path().join("data"),
            socket: socket.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            secrets: Arc::new(MemorySecrets::new()),
            timer: Arc::new(SystemTimer),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning::default(),
        }))
        .unwrap();
    let mut api = Api::connect(&socket);
    let hello = json!({"client": "app", "client_version": "timings", "api_version": 1});
    api.ok("hello", &hello);

    let armctl = env!("CARGO_BIN_EXE_armctl");
    let slack = json!({"id": "slack", "name": "Slack", "mode": {"mode": "command",
        "program": armctl, "args": ["bridge", "mock", "--scenario", "slack"], "env": []}});
    let (_, register_command) = api.ok("bridges.register", &slack);
    // Its hello and its history pushed.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (got, _) = api.ok("bridges.get", &json!({"id": "slack"}));
        let (cov, _) = api.ok("coverage", &json!({"bridge": "slack"}));
        let state = got["status"]["state"].as_str().unwrap_or("").to_owned();
        if ["ok", "degraded", "needs_settings"].contains(&state.as_str())
            && cov["scopes"].as_array().is_some_and(|s| !s.is_empty())
        {
            break;
        }
        assert!(Instant::now() < deadline, "slack never came up: {got}");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Quiet: whatever it pushes at start has landed.
    std::thread::sleep(Duration::from_secs(2));

    let mut rows: Vec<(String, Vec<Duration>)> = Vec::new();
    let mut time = |api: &mut Api, label: &str, params: Value, n: usize| {
        let method = label.split(' ').next().unwrap();
        let times = (0..n).map(|_| api.ok(method, &params).1).collect();
        rows.push((label.to_owned(), times));
    };
    time(&mut api, "hello", hello.clone(), 50);
    time(&mut api, "status", json!({}), 50);
    time(&mut api, "bridges.list", json!({}), 50);
    time(&mut api, "bridges.get", json!({"id": "slack"}), 50);
    time(
        &mut api,
        "bridges.log",
        json!({"id": "slack", "limit": 100}),
        50,
    );
    time(&mut api, "bridges.settings_get", json!({"id": "slack"}), 50);
    time(&mut api, "bridges.test", json!({"id": "slack"}), 50);
    time(&mut api, "bridges.scan_now", json!({"id": "slack"}), 20);
    time(&mut api, "coverage (slack)", json!({"bridge": "slack"}), 50);
    time(&mut api, "coverage (all)", json!({}), 50);
    time(
        &mut api,
        "events.search (words)",
        json!({"text": "release", "limit": 50}),
        50,
    );
    time(
        &mut api,
        "events.search (newest)",
        json!({"text": "", "limit": 50}),
        50,
    );
    let mut sub = Vec::new();
    let mut unsub = Vec::new();
    for topic in ["bridges", "coverage", "bridge_log:slack"] {
        for _ in 0..20 {
            sub.push(api.ok("subscribe", &json!({"topic": topic})).1);
            unsub.push(api.ok("unsubscribe", &json!({"topic": topic})).1);
        }
    }
    rows.push(("subscribe".into(), sub));
    rows.push(("unsubscribe".into(), unsub));

    // Settings: put back what is there, at its revision. The bridge's own save is in it.
    let mut put = Vec::new();
    for _ in 0..10 {
        let (settings, _) = api.ok("bridges.settings_get", &json!({"id": "slack"}));
        let s = &settings["settings"];
        let params = json!({"id": "slack", "put": {"base_revision": s["revision"],
                                                    "values": s["values"]}});
        put.push(api.ok("bridges.settings_put", &params).1);
    }
    rows.push(("bridges.settings_put".into(), put));

    // URL bridges: no process, so each call is the daemon's own work and the keyring's.
    let (mut reg, mut upd, mut tok, mut regen, mut off, mut on, mut rem) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    for i in 0..10 {
        let id = format!("url-{i}");
        let url = format!("http://127.0.0.1:{}", 47900 + i);
        reg.push(
            api.ok(
                "bridges.register",
                &json!({"id": id, "name": id, "mode": {"mode": "url", "base_url": url}}),
            )
            .1,
        );
        upd.push(api.ok("bridges.update", &json!({"id": id, "name": format!("{id} b"), "mode": {"mode": "url", "base_url": url}})).1);
        tok.push(api.ok("bridges.token", &json!({"id": id})).1);
        regen.push(api.ok("bridges.regenerate_token", &json!({"id": id})).1);
        off.push(
            api.ok("bridges.set_enabled", &json!({"id": id, "enabled": false}))
                .1,
        );
        on.push(
            api.ok("bridges.set_enabled", &json!({"id": id, "enabled": true}))
                .1,
        );
        rem.push(api.ok("bridges.remove", &json!({"id": id})).1);
    }
    rows.push(("bridges.register (url)".into(), reg));
    rows.push(("bridges.update (url)".into(), upd));
    rows.push(("bridges.token".into(), tok));
    rows.push(("bridges.regenerate_token".into(), regen));
    rows.push(("bridges.set_enabled off".into(), off));
    rows.push(("bridges.set_enabled on".into(), on));
    rows.push(("bridges.remove".into(), rem));
    // A command bridge: its process stops (SIGTERM) and starts again.
    let restart: Vec<Duration> = (0..5)
        .map(|_| api.ok("bridges.restart", &json!({"id": "slack"})).1)
        .collect();
    rows.push(("bridges.restart (command)".into(), restart));
    rows.push(("bridges.register (command)".into(), vec![register_command]));

    let (status, _) = api.ok("status", &json!({}));
    println!(
        "\n{} events, {} scopes stored\n{:<28} {:>7} {:>7} {:>7} {:>4}  (µs, as the client sees it)",
        status["events"], status["scopes"], "method", "p50", "p95", "max", "n"
    );
    for (method, times) in rows {
        println!("{method:<28} {}", micros(times));
    }
    runtime.block_on(running.stop());
}
