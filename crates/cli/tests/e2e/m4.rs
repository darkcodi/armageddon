//! What M4's end-to-end tests share: the mock as a URL bridge behind a [`Relay`], BRIEF §10's
//! cards proposed through `dev.propose`, approving as the app does, and the Inbox as the app
//! keeps it from the `inbox` topic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use armageddon_proto::jcs::PayloadHash;
use serde_json::{Value, json};

use crate::harness::{Api, DEADLINE, E2e, UrlMock, free_port, history_played, register_url_at};
use crate::relay::Relay;

/// The mock playing `scenario` as URL bridge `id`, the daemon calling it through `calls`; its
/// pushes go to the daemon through `pushes`.
pub struct Bridge {
    pub mock: UrlMock,
    pub calls: Relay,
    pub pushes: Relay,
}

impl Bridge {
    /// The mock's state folder: its `executions.json` and its queue.
    pub fn state(&self) -> &Path {
        &self.mock.state
    }

    /// How many times the mock executed `key`.
    pub fn executions(&self, key: &str) -> u32 {
        armageddon_mock::executions(self.state())
            .unwrap()
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// Every key the mock executed, with its count.
    pub fn all_executions(&self) -> BTreeMap<String, u32> {
        armageddon_mock::executions(self.state()).unwrap()
    }

    /// The next action of `kind` ends as `outcome` (`armctl bridge mock next`'s words).
    pub fn queue(&self, kind: &str, outcome: &str) {
        armageddon_mock::queue(self.state(), kind, &outcome.parse().unwrap()).unwrap();
    }

    /// The Posts of `key` the daemon made, as the relay passed them on or cut them.
    pub fn posts(&self, key: &str) -> Vec<Value> {
        self.calls
            .of("POST", "/v1/actions")
            .iter()
            .map(|s| s.json())
            .filter(|b| b["idempotency_key"] == key)
            .collect()
    }

    /// The Gets of `key` the daemon made.
    pub fn gets(&self, key: &str) -> usize {
        self.calls.of("GET", &format!("/v1/actions/{key}")).len()
    }
}

/// Registers URL bridge `id` and starts the mock playing `scenario` behind relays both ways;
/// returns once its history is stored.
pub async fn bridge(e2e: &mut E2e, api: &mut Api, id: &str, scenario: &str) -> Bridge {
    let mock_port = free_port();
    let calls = Relay::start(mock_port);
    let token = register_url_at(api, id, calls.port).await;
    let daemon_port = e2e.running().local_addr().port();
    let pushes = Relay::start(daemon_port);
    // The mock announces where it listens; the daemon must have the relay before it.
    pushes.rewrite(
        &format!("http://127.0.0.1:{mock_port}"),
        &format!("http://127.0.0.1:{}", calls.port),
    );
    let state = e2e.path(&format!("url-bridges/{id}"));
    std::fs::create_dir_all(&state).unwrap();
    let mock = UrlMock {
        id: id.to_owned(),
        scenario: scenario.to_owned(),
        port: mock_port,
        token,
        state,
    };
    let proc = mock.spawn(&format!("http://127.0.0.1:{}", pushes.port));
    e2e.procs.push(proc);
    // Asked again after each push on `coverage`, or a lull of a second, as `E2e::until` does;
    // on its deadline, the mock's log and what each relay was given say why.
    let mut watch = e2e.api().await;
    watch.ok("subscribe", json!({"topic": "coverage"})).await;
    let end = tokio::time::Instant::now() + DEADLINE;
    while !history_played(api, id).await {
        let left = end.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            let log = std::fs::read_to_string(mock.state.with_extension("log")).unwrap_or_default();
            let seen = |r: &Relay| {
                r.seen()
                    .iter()
                    .map(|s| format!("{} {}", s.method, s.path))
                    .collect::<Vec<_>>()
            };
            panic!(
                "{id}'s history: not within {DEADLINE:?}\nthe mock's log:\n{log}\ncalls: {:?}\n\
                 pushes: {:?}",
                seen(&calls),
                seen(&pushes)
            );
        }
        if watch.push(left.min(Duration::from_secs(1))).await.is_some() {
            // A history comes as many reports: what is queued is read before asking again.
            while watch.push(Duration::from_millis(5)).await.is_some() {}
        }
    }
    Bridge {
        mock,
        calls,
        pushes,
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// BRIEF §10's card `name` (`fixtures/cards/`), as `dev.propose`'s params, its key made
/// `<key>-<suffix>` so each test's proposal is new. Normalizes legacy v0.2 provenance fields
/// in-memory to the v0.3.0 schema without altering `fixtures/cards/`.
pub fn card(name: &str, suffix: &str) -> Value {
    let text = std::fs::read_to_string(root().join(format!("fixtures/cards/{name}.json"))).unwrap();
    let mut card: Value = serde_json::from_str(&text).unwrap();
    let key = format!("{}-{suffix}", card["key"].as_str().unwrap());
    card["key"] = json!(key);
    if let Some(prov) = card
        .pointer_mut("/packet/provenance")
        .and_then(Value::as_object_mut)
    {
        match prov.get("by").and_then(Value::as_str) {
            Some("agent") if !prov.contains_key("kind") => {
                prov.remove("role");
                prov.insert("kind".into(), json!("lead"));
            }
            Some("playbook") if !prov.contains_key("id") => {
                prov.insert("id".into(), json!("pb_01JFN000000000000000000000"));
            }
            _ => {}
        }
    }
    card
}

/// `dev.propose`; the proposal's id.
pub async fn propose(api: &mut Api, params: Value) -> String {
    let proposed = api.ok("dev.propose", params).await;
    proposed["proposal"].as_str().unwrap().to_owned()
}

/// `proposals.get`.
pub async fn get(api: &mut Api, id: &str) -> Value {
    api.ok("proposals.get", json!({"id": id})).await
}

/// The approve call's params for the proposal as it stands, as the app makes them.
pub async fn approval(api: &mut Api, id: &str) -> Value {
    let proposal = get(api, id).await;
    json!({"id": id, "revision": proposal["brief"]["what"]["revision"],
           "payload_hash": proposal["action"]["payload_hash"]})
}

/// Approves the proposal; its brief, and the action's key.
pub async fn approve(api: &mut Api, id: &str) -> (Value, String) {
    let params = approval(api, id).await;
    let brief = api.ok("proposals.approve", params).await;
    let key = key_of(&brief);
    (brief, key)
}

/// `edit_and_approve` with `payload`, hashed as the app hashes it; the brief and the key.
pub async fn edit_and_approve(api: &mut Api, id: &str, payload: Value) -> (Value, String) {
    let proposal = get(api, id).await;
    let kind = proposal["brief"]["what"]["kind"].as_str().unwrap();
    let preconditions = proposal["action"]["preconditions"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let hash = PayloadHash::of(kind, &payload, &preconditions).unwrap();
    let brief = api
        .ok(
            "proposals.edit_and_approve",
            json!({"id": id, "base_revision": proposal["brief"]["what"]["revision"],
                   "payload": payload, "payload_hash": hash}),
        )
        .await;
    let key = key_of(&brief);
    (brief, key)
}

/// The action's key in a brief that has an approval.
pub fn key_of(brief: &Value) -> String {
    brief["state"]["approval"]["idempotency_key"]
        .as_str()
        .unwrap_or_else(|| panic!("no approval: {brief}"))
        .to_owned()
}

/// The preconditions `id`'s hello declares for `kind`.
pub async fn declared(api: &mut Api, id: &str, kind: &str) -> Vec<String> {
    let bridge = api.ok("bridges.get", json!({"id": id})).await;
    bridge["hello"]["action_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == kind)
        .unwrap_or_else(|| panic!("{id} declares no {kind}: {bridge}"))["preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect()
}

/// The Inbox as the app keeps it: the `inbox` topic's snapshot, then each push applied.
pub struct Inbox {
    api: Api,
    seq: u64,
    pub rows: BTreeMap<String, Value>,
}

impl Inbox {
    pub async fn subscribe(e2e: &E2e) -> Self {
        let mut api = e2e.api().await;
        let subscribed = api.ok("subscribe", json!({"topic": "inbox"})).await;
        // An empty Inbox has no `rows`.
        let rows = subscribed["snapshot"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| (r["id"].as_str().unwrap().to_owned(), r.clone()))
            .collect();
        Self {
            api,
            seq: subscribed["seq"].as_u64().unwrap(),
            rows,
        }
    }

    fn apply(&mut self, push: &Value) {
        assert_eq!(push["topic"], "inbox", "{push}");
        let seq = push["seq"].as_u64().unwrap();
        assert_eq!(seq, self.seq + 1, "a gap in the inbox topic: {push}");
        self.seq = seq;
        let data = &push["data"];
        match data["change"].as_str().unwrap() {
            "row" => {
                let row = &data["row"];
                self.rows
                    .insert(row["id"].as_str().unwrap().to_owned(), row.clone());
            }
            "removed" => {
                self.rows.remove(data["row"]["id"].as_str().unwrap());
            }
            _ => {}
        }
    }

    /// Applies pushes until `done` holds of the rows, within the deadline.
    pub async fn until(&mut self, what: &str, done: impl Fn(&BTreeMap<String, Value>) -> bool) {
        let end = tokio::time::Instant::now() + DEADLINE;
        while !done(&self.rows) {
            let left = end.saturating_duration_since(tokio::time::Instant::now());
            let push = self
                .api
                .push(left)
                .await
                .unwrap_or_else(|| panic!("{what}: not within {DEADLINE:?}: {:?}", self.rows));
            self.apply(&push);
        }
    }

    /// Waits until `id`'s row is in the state `state`; the row.
    pub async fn row_in(&mut self, id: &str, state: &str) -> Value {
        self.until(&format!("{id} {state} in the Inbox"), |rows| {
            rows.get(id).is_some_and(|r| r["state"]["state"] == state)
        })
        .await;
        self.rows[id].clone()
    }

    /// Waits until `id`'s row has left the Inbox.
    pub async fn gone(&mut self, id: &str) {
        self.until(&format!("{id} gone from the Inbox"), |rows| {
            !rows.contains_key(id)
        })
        .await;
    }
}

/// Waits until `id`'s state is `want`, asking again after each push on `inbox` or a second.
pub async fn until_state(e2e: &E2e, id: &str, want: &str) -> Value {
    let id = id.to_owned();
    let want = want.to_owned();
    e2e.until("inbox", &format!("{id} {want}"), async |api| {
        let proposal = get(api, &id).await;
        (proposal["brief"]["state"]["state"] == want.as_str()).then_some(proposal)
    })
    .await
}
