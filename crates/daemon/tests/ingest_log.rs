//! The daemon's log, captured whole while bridges push with their tokens in every place a
//! token can go: no token reaches it, and each request has its one line. Its own test binary:
//! the subscriber it installs is the process's.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use armageddon_core::token::{Token, mask_all};
use common::{config, events, gzip, hello, start};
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

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

const URL: &str = "http://127.0.0.1:47900";

#[tokio::test(flavor = "multi_thread")]
async fn no_token_reaches_the_log_and_each_request_has_its_line() {
    let capture = Capture::default();
    let writer = capture.clone();
    armageddond::log::init(tracing::Level::DEBUG, move || writer.clone()).unwrap();

    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    let token = d.register_url("slack", URL).await;
    let other = d.register_url("jira", "http://127.0.0.1:47901").await;
    let unknown = Token::generate().unwrap();
    let secret = token.expose();

    // In the headers, the path, the query and the bodies, valid and not.
    d.hello(&token, URL).await;
    let mut bad_hello = hello(URL);
    bad_hello["base_url"] = json!(format!("http://127.0.0.1:1/{secret}"));
    bad_hello["message"] = json!(secret);
    d.post("/v1/hello", &token, &bad_hello).await;
    let mut event = events(0..1);
    event["events"][0]["text"] = json!(format!("my token is {secret}"));
    event["events"][0]["occurred_at"] = json!(secret);
    d.post("/v1/events", &token, &event).await;
    d.post("/v1/events", &unknown, &json!({"events": [secret]}))
        .await;
    d.post("/v1/status", &other, &json!({"state": secret}))
        .await;
    d.send(
        "GET",
        &format!("/v1/{secret}?t={secret}"),
        Some(secret),
        None,
        &[],
    )
    .await;
    // Percent-encoded inside the token: an invisible character, a `-` as `%2D`, a NUL, a line
    // break and a tab. Decoded and without control characters before it is logged, the token
    // is whole when masked; and so in the 404's echo.
    let (head, tail) = secret.split_at(8);
    for inside in ["%E2%80%8B", "%2D", "%00", "%0A", "%09"] {
        let answer = d
            .send(
                "GET",
                &format!("/v1/{head}{inside}{tail}"),
                Some(secret),
                None,
                &[],
            )
            .await;
        assert_eq!(answer.status, 404);
        let echoed = String::from_utf8_lossy(&answer.bytes).into_owned();
        assert!(!echoed.contains(tail), "{echoed}");
        assert!(echoed.contains("armb_[redacted]"), "{echoed}");
    }
    d.send(
        "POST",
        "/v1/events",
        Some(secret),
        Some(format!("{{\"events\": [{secret}").into_bytes()),
        &[("content-type", secret)],
    )
    .await;
    d.send(
        "POST",
        "/v1/events",
        Some(secret),
        Some(vec![1]),
        &[("content-encoding", secret)],
    )
    .await;

    // A gzip bomb: what it came to is logged, at most 8 MiB and the last piece offered.
    let mut big = b"{\"events\": [\"".to_vec();
    big.extend(std::iter::repeat_n(b'a', 64 * 1024 * 1024));
    let bomb = d
        .send(
            "POST",
            "/v1/events",
            Some(secret),
            Some(gzip(&big)),
            &[("content-encoding", "gzip")],
        )
        .await;
    assert_eq!(bomb.status, 413);
    d.close().await;

    let log = capture.text();
    assert!(!log.contains(secret), "{log}");
    assert!(!log.contains(other.expose()), "{log}");
    assert!(!log.contains(unknown.expose()), "{log}");
    assert_eq!(mask_all(&log), log, "{log}");
    assert!(log.contains("armb_[redacted]"), "{log}");

    let lines: Vec<&str> = log.lines().filter(|l| l.contains(" request ")).collect();
    assert_eq!(lines.len(), 14, "{log}");
    for (line, expected) in lines.iter().zip([
        "method=POST path=\"/v1/hello\" status=200 bridge=\"slack\"",
        "method=POST path=\"/v1/hello\" status=422 bridge=\"slack\"",
        "method=POST path=\"/v1/events\" status=200 bridge=\"slack\"",
        "method=POST path=\"/v1/events\" status=401 bridge=\"-\"",
        "method=POST path=\"/v1/status\" status=400 bridge=\"jira\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=GET path=\"/v1/armb_[redacted]\" status=404 bridge=\"slack\"",
        "method=POST path=\"/v1/events\" status=400 bridge=\"slack\"",
        "method=POST path=\"/v1/events\" status=400 bridge=\"slack\"",
        "method=POST path=\"/v1/events\" status=413 bridge=\"slack\"",
    ]) {
        assert!(line.contains(expected), "{line}\n  wanted {expected}");
        assert!(line.contains(" ms="), "{line}");
    }
    let inflated: usize = lines[13]
        .split_whitespace()
        .find_map(|f| f.strip_prefix("body_bytes="))
        .unwrap()
        .parse()
        .unwrap();
    let max = armageddon_proto::limits::MAX_PUSH_BODY_BYTES;
    assert!(inflated > max && inflated <= max + 64 * 1024, "{inflated}");
}
