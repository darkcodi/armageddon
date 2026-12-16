//! A settings secret travels once, to its bridge, and is kept nowhere (SPEC §9.3, §19): not in
//! the database, its write-ahead log, or the daemon's log. Its own test binary: the log
//! subscriber it installs is the process's.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use armageddon_proto::SettingsPut;
use common::fake::{Fake, PutAnswer};
use common::{config, hello, id, start};
use serde_json::json;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const SECRET: &str = "xoxp-7f3a9c41e2-the-settings-secret";

/// How many times `needle` is in `hay`.
fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settings_secret_reaches_its_bridge_once_and_is_kept_nowhere() {
    let capture = Capture::default();
    let writer = capture.clone();
    armageddond::log::init(tracing::Level::TRACE, move || writer.clone()).unwrap();

    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    let fake = Fake::start().await;
    let token = d.register_url("slack", &fake.url).await;
    let mut h = hello(&fake.url);
    h["settings_schema"] = json!({"type": "object", "properties": {
        "api_token": {"type": "string", "format": "secret"}
    }});
    assert_eq!(d.post("/v1/hello", &token, &h).await.status, 200);

    let put: SettingsPut = serde_json::from_value(json!({
        "base_revision": "r1",
        "values": {"channel": "C0123"},
        "secrets": {"api_token": SECRET}
    }))
    .unwrap();
    fake.answer_puts(PutAnswer::Saved {
        restart_required: false,
    });
    let reply = d.links.put_settings(&id("slack"), &put).await.unwrap();
    assert_eq!(reply.revision.as_str(), "r2");
    // A refused put goes the same way.
    let refused = d.links.put_settings(&id("slack"), &put).await.unwrap_err();
    assert!(!format!("{refused:?} {}", refused.message).contains(SECRET));

    // The bridge got it, once per put.
    let puts = fake.puts();
    assert_eq!(puts.len(), 2);
    for body in &puts {
        assert_eq!(count(body, SECRET.as_bytes()), 1);
    }

    // The database and its WAL, while the daemon runs and after it stops.
    let files = |dir: &std::path::Path| -> Vec<(String, Vec<u8>)> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    };
    let running = files(data.path());
    assert!(
        running.iter().any(|(name, _)| name.ends_with("-wal")),
        "{:?}",
        running.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    d.close().await;
    for (name, bytes) in running.into_iter().chain(files(data.path())) {
        assert_eq!(count(&bytes, SECRET.as_bytes()), 0, "{name}");
        assert!(!bytes.is_empty() || name.ends_with("-shm") || name.ends_with("-wal"));
    }

    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("settings put"), "{log}");
    assert!(!log.contains(SECRET), "{log}");
}

/// What a bridge put in its settings' `values` at a secret's place.
const LEAKED: &str = "zq7-a-secret-in-the-values";

/// The `settings_secret_dropped` lines in `slack`'s log.
fn told(d: &common::Daemon) -> Vec<armageddon_proto::local_api::bridges::DaemonEvent> {
    use armageddon_proto::local_api::bridges::{DaemonEvent, Event, LogLine};
    d.sup
        .tail(&id("slack"), 100)
        .into_iter()
        .filter_map(|line| match line {
            LogLine::Daemon(line) => match line.event {
                Event::Known(event @ DaemonEvent::SettingsSecretDropped { .. }) => Some(event),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_a_bridge_puts_in_its_values_is_left_out_and_said_once_a_hello() {
    use armageddon_proto::local_api::bridges::DaemonEvent;
    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    let fake = Fake::start().await;
    let token = d.register_url("slack", &fake.url).await;
    let mut h = hello(&fake.url);
    h["settings_schema"] = json!({"type": "object", "properties": {
        "server": {"type": "object", "properties": {
            "token": {"type": "string", "format": "secret"},
            "host": {"type": "string"}
        }},
        "retries": {"type": "integer"},
        "api_key": {"type": "string", "format": "secret"},
        "smtp.password": {"type": "string", "format": "secret"}
    }});
    assert_eq!(d.post("/v1/hello", &token, &h).await.status, 200);
    // Against SPEC §9.2: the secret's value among the values.
    fake.set_settings(json!({
        "revision": "r1",
        "values": {
            "server": {"token": LEAKED, "host": "chat.example"},
            "retries": 3,
            "api_key": format!("{LEAKED}-2"),
            "smtp.password": format!("{LEAKED}-3")
        },
        "secrets_set": ["server.token", "api_key"]
    }));

    for _ in 0..2 {
        let got = d.links.settings(&id("slack")).await.unwrap();
        let answered = serde_json::to_string(&got).unwrap();
        assert!(!answered.contains(LEAKED), "{answered}");
        let values = serde_json::to_value(&got.settings.values).unwrap();
        assert_eq!(
            values,
            json!({"server": {"host": "chat.example"}, "retries": 3})
        );
        assert_eq!(got.settings.secrets_set.len(), 2);
    }
    let once = DaemonEvent::SettingsSecretDropped {
        fields: vec![
            "api_key".to_owned(),
            "server.token".to_owned(),
            "smtp.password".to_owned(),
        ],
        more: 0,
    };
    assert_eq!(told(&d), std::slice::from_ref(&once));

    // A new hello may be a new version: told again if it still does it.
    assert_eq!(d.post("/v1/hello", &token, &h).await.status, 200);
    d.links.settings(&id("slack")).await.unwrap();
    d.links.settings(&id("slack")).await.unwrap();
    assert_eq!(told(&d), [once.clone(), once]);
    d.close().await;
}
