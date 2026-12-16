//! SPEC §21.1, a new bridge's first start: hello `needs_settings` with its message, its schema
//! and no scopes; the settings with the token in `secrets`; then hello `ok` with its scopes. The
//! token went to the bridge once: SPEC §9.3 gives it to the bridge to keep, so it is in the
//! bridge's own `secrets.json` (0600), and in no other byte of the data folder or any log.
//!
//! Where the scenario differs from SPEC's words: it is confluence (the scenario that starts in
//! `needs_settings`), its settings are a base URL and a token, and none of them restarts it, so
//! the second hello comes from the same process.

use std::os::unix::fs::PermissionsExt as _;

use serde_json::json;

use crate::harness::{E2e, files, holds, log};

#[tokio::test(flavor = "multi_thread")]
async fn a_new_bridge_s_first_start() {
    let mut e2e = E2e::start().await;
    let mut api = e2e.api().await;
    e2e.command_mock(&mut api, "confluence", "confluence").await;

    let first = e2e
        .until("bridges", "the first hello", async |api| {
            let b = api.ok("bridges.get", json!({"id": "confluence"})).await;
            (b["status"]["state"] == "needs_settings").then_some(b)
        })
        .await;
    assert_eq!(first["status"]["message"], "Needs a base URL and a token");
    assert_eq!(first["hello"]["scopes"], json!([]), "{first}");
    let settings = api
        .ok("bridges.settings_get", json!({"id": "confluence"}))
        .await;
    let properties = &settings["schema"]["properties"];
    assert!(
        properties["base_url"].is_object() && properties["api_token"].is_object(),
        "{settings}"
    );

    // The token: this run's own, so finding it anywhere is this test's doing.
    let token = format!(
        "e2e-token-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    );
    let reply = api
        .ok(
            "bridges.settings_put",
            json!({"id": "confluence", "put": {
                "base_revision": settings["settings"]["revision"],
                "values": {"base_url": "https://wiki.example.test"},
                "secrets": {"api_token": token}}}),
        )
        .await;
    assert!(reply["revision"].is_string(), "{reply}");
    assert_ne!(
        reply["revision"], settings["settings"]["revision"],
        "{reply}"
    );
    assert_eq!(reply["restart_required"], false, "{reply}");

    let second = e2e
        .until("bridges", "the hello with its scopes", async |api| {
            let b = api.ok("bridges.get", json!({"id": "confluence"})).await;
            let scopes = b["hello"]["scopes"].as_array().map_or(0, Vec::len);
            (b["status"]["state"] == "ok" && scopes > 0).then_some(b)
        })
        .await;
    assert!(
        second["hello"]["scopes"][0]["interval_seconds"].is_u64(),
        "{second}"
    );
    let now = api
        .ok("bridges.settings_get", json!({"id": "confluence"}))
        .await;
    assert_eq!(now["settings"]["revision"], reply["revision"]);
    let lines = api
        .ok("bridges.log", json!({"id": "confluence", "limit": 1000}))
        .await;
    e2e.stop().await;

    // The bridge keeps it, as SPEC §9.3 says: in its secrets.json, 0600, and nowhere else of
    // its folder.
    let own = e2e.data().join("bridges/confluence");
    let secrets = own.join("secrets.json");
    assert!(
        holds(&std::fs::read(&secrets).unwrap(), token.as_bytes()),
        "the bridge keeps it"
    );
    let mode = std::fs::metadata(&secrets).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    // Every other byte of the data folder: the database, its -wal and -shm, the bridge's
    // settings, outbox and log.
    let all = files(&e2e.data());
    assert!(all.iter().any(|(p, _)| p.ends_with("armageddon.db")));
    for (path, bytes) in &all {
        if *path != secrets {
            assert!(!holds(bytes, token.as_bytes()), "{}", path.display());
        }
    }
    assert!(!log().contains(&token), "the daemon's log");
    assert!(!lines.to_string().contains(&token), "bridges.log");
    // Nor the token the daemon gave the bridge: it is in the keyring and the bridge's
    // environment only.
    let own = e2e.token("confluence");
    for (path, bytes) in &all {
        assert!(!holds(bytes, own.as_bytes()), "{}", path.display());
    }
    assert!(!log().contains(&own), "the daemon's log");
    assert!(!lines.to_string().contains(&own), "bridges.log");
}
