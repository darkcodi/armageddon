//! SPEC §20.2's fourteen checks, run in this order: 1, 2, 3, 11 (every later call carries
//! unknown fields too), 4, 5, 6, 7 (with the plan's resend in another key order), 8, 9, 10,
//! 12, 13 and 14. Each waits with a deadline of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_bridge::client::BridgeClient;
use armageddon_proto::settings::SettingsSchema;
use armageddon_proto::{BridgeState, Hello, ScanStatus};
use serde_json::{Map, Value, json};

use crate::daemon::{ReportSeen, Seen, State};
use crate::{Verdict, Verdict::*};

/// How long an outcome may take to come (SPEC §17.3's call limit is 10 s; a scan's outcome
/// comes after its reports).
const OUTCOME_WITHIN: Duration = Duration::from_secs(60);
/// How long the hello after a successful `PUT` may take.
const HELLO_AFTER_PUT: Duration = Duration::from_secs(30);
/// How long check 14 waits for what it refused to come again.
const RETRIES_WITHIN: Duration = Duration::from_secs(40);
/// The secret check 4 sets when `--settings` gives none.
pub const TEST_SECRET: &str = "armageddon-check-secret-value";

/// The calls the checker makes as they are, unknown fields and wrong tokens included.
pub(crate) struct Raw {
    http: reqwest::Client,
    base: String,
    token: String,
}

/// Which token a raw call carries.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Auth {
    Right,
    Wrong,
    None,
}

impl Raw {
    pub(crate) fn new(base: &str, token: &str) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
        })
    }

    /// One call: its status and its body as JSON (`null` when it isn't).
    pub(crate) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        auth: Auth,
    ) -> Result<(u16, Value), String> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("armageddon-protocol", "1");
        match auth {
            Auth::Right => request = request.bearer_auth(&self.token),
            Auth::Wrong => {
                request = request.bearer_auth("armb_not-the-token-0000000000000000000000000")
            }
            Auth::None => {}
        }
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|e| e.to_string())?;
        if bytes.len() > armageddon_proto::limits::MAX_RESULT_BYTES * 2 {
            return Err("an answer over SPEC §18's limit".to_owned());
        }
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn json(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value), String> {
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        self.call(method, path, Some(bytes), Auth::Right).await
    }
}

/// What the checks share.
pub(crate) struct Run {
    pub(crate) state: Arc<State>,
    pub(crate) raw: Raw,
    pub(crate) client: BridgeClient,
    pub(crate) hello: Hello,
    /// `--settings`: the values and secrets check 4's successful `PUT` sets.
    pub(crate) settings: Option<Value>,
}

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}

fn at(offset_seconds: i64) -> String {
    (now() + jiff::SignedDuration::from_secs(offset_seconds)).to_string()
}

fn key() -> String {
    armageddon_core::ids::idempotency_key(now())
        .map(|k| k.to_string())
        .unwrap_or_else(|_| "act_01JFAX3K6Q0W8M9V2B7N4C5D1E".to_owned())
}

fn request_id() -> String {
    armageddon_core::ids::request_id(now())
        .map(|k| k.to_string())
        .unwrap_or_else(|_| "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q".to_owned())
}

fn echo(key: &str, text: &str) -> Value {
    json!({"idempotency_key": key, "kind": "test.echo", "payload": {"text": text},
        "preconditions": {}, "deadline": at(120)})
}

fn ping(id: &str) -> Value {
    json!({"request_id": id, "kind": "test.ping", "params": {}, "deadline": at(60)})
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn list(items: &[String]) -> String {
    match items.len() {
        0 => "nothing".to_owned(),
        1..=3 => items.join(", "),
        n => format!("{}, and {} more", items[..3].join(", "), n - 3),
    }
}

impl Run {
    /// Waits for the outcome of an action key or a request id.
    async fn outcome(&self, id: &str, within: Duration) -> Option<Value> {
        let id = id.to_owned();
        self.state
            .wait_for(within, |s| !s.outcome(&id).is_empty())
            .await
            .then(|| self.state.seen().outcome(&id).first().cloned())
            .flatten()
    }

    fn current(&self) -> Hello {
        self.state
            .seen()
            .current()
            .cloned()
            .unwrap_or_else(|| self.hello.clone())
    }

    fn configured(&self) -> bool {
        let hello = self.current();
        hello.state != BridgeState::NeedsSettings
            && hello.scopes.iter().any(|s| s.interval_seconds.is_some())
    }

    /// Check 2: Calls without a token, or with a wrong one, get `401`.
    pub(crate) async fn token(&self) -> Verdict {
        let body = |v: Value| serde_json::to_vec(&v).ok();
        let calls = [
            ("GET", "/v1/health".to_owned(), None),
            ("GET", "/v1/settings".to_owned(), None),
            (
                "PUT",
                "/v1/settings".to_owned(),
                body(json!({"base_revision": "stale", "values": {}})),
            ),
            (
                "POST",
                "/v1/actions".to_owned(),
                body(echo(&key(), "token")),
            ),
            ("GET", format!("/v1/actions/{}", key()), None),
            ("POST", "/v1/requests".to_owned(), body(ping(&request_id()))),
        ];
        let mut wrong = Vec::new();
        for (method, path, body) in &calls {
            for (auth, how) in [
                (Auth::None, "without a token"),
                (Auth::Wrong, "with a wrong one"),
            ] {
                match self.raw.call(method, path, body.clone(), auth).await {
                    Ok((401, _)) => {}
                    Ok((status, _)) => wrong.push(format!("{method} {path} {how}: {status}")),
                    Err(e) => wrong.push(format!("{method} {path} {how}: {e}")),
                }
            }
        }
        if wrong.is_empty() {
            Pass(format!("{} calls, each 401", calls.len() * 2))
        } else {
            Fail(list(&wrong))
        }
    }

    /// Check 3: Health answers within 2 s, with a valid state.
    pub(crate) async fn health(&self) -> Verdict {
        let started = Instant::now();
        let check = self.client.health().await;
        match check.result {
            Ok(health) => Pass(format!(
                "{} in {} ms",
                health.state,
                started.elapsed().as_millis()
            )),
            Err(e) => Fail(e.to_string()),
        }
    }

    /// Check 11: Unknown fields in every call are ignored.
    pub(crate) async fn unknown_fields(&self) -> Verdict {
        let unknown = json!({"nested": {"field": true}});
        let mut wrong = Vec::new();

        let put = json!({"base_revision": "stale-revision", "values": {}, "x_check": unknown});
        match self.raw.json("PUT", "/v1/settings", &put).await {
            Ok((409, _)) => {}
            Ok((status, body)) => wrong.push(format!(
                "a stale PUT with an unknown field: {status} {}, not 409",
                code(&body)
            )),
            Err(e) => wrong.push(format!("PUT /v1/settings: {e}")),
        }

        let id = request_id();
        let mut request = ping(&id);
        request["x_check"] = unknown.clone();
        request["params"]["x_check"] = unknown.clone();
        match self.raw.json("POST", "/v1/requests", &request).await {
            Ok((202, _)) => match self.outcome(&id, OUTCOME_WITHIN).await {
                Some(o) if o["status"] == "completed" => {}
                Some(o) => wrong.push(format!("test.ping with unknown fields: {}", o["status"])),
                None => wrong.push("test.ping with unknown fields: no outcome".to_owned()),
            },
            Ok((status, body)) => wrong.push(format!(
                "test.ping with unknown fields: {status} {}",
                code(&body)
            )),
            Err(e) => wrong.push(format!("POST /v1/requests: {e}")),
        }

        let k = key();
        let mut action = echo(&k, "unknown fields");
        action["x_check"] = unknown.clone();
        action["context"] = json!({"x_check": unknown});
        match self.raw.json("POST", "/v1/actions", &action).await {
            Ok((202, _)) => match self.outcome(&k, OUTCOME_WITHIN).await {
                Some(o) if o["status"] == "succeeded" => {}
                Some(o) => wrong.push(format!("test.echo with unknown fields: {}", o["status"])),
                None => wrong.push("test.echo with unknown fields: no outcome".to_owned()),
            },
            Ok((status, body)) => wrong.push(format!(
                "test.echo with unknown fields: {status} {}",
                code(&body)
            )),
            Err(e) => wrong.push(format!("POST /v1/actions: {e}")),
        }
        if wrong.is_empty() {
            Pass(
                "a PUT, a request and an action with fields it doesn't know, each as without; \
                  every answer of the checker's carried one too"
                    .to_owned(),
            )
        } else {
            Fail(list(&wrong))
        }
    }

    /// Check 4: Settings: `GET` withholds secrets; `PUT` sets a secret, which shows in
    /// `secrets_set` and not in `values`; a stale `base_revision` gets `409`; an invalid value gets
    /// `422` with a path; a new hello follows a successful `PUT`, and nothing made under the new
    /// settings comes before it.
    pub(crate) async fn settings(&self) -> Verdict {
        let hello = self.current();
        let Some(schema) = hello.settings_schema.clone() else {
            return NotRun("the bridge declares no settings".to_owned());
        };
        let secrets = SettingsSchema::read(&schema).secret_paths();
        let mut wrong = Vec::new();

        let got = match self.client.settings().await {
            Ok(got) => got,
            Err(e) => return Fail(format!("GET /v1/settings: {e}")),
        };
        let mut values = serde_json::to_value(&got.values).unwrap_or(Value::Null);
        for path in &secrets {
            if value_at(&values, path).is_some() {
                wrong.push(format!("GET shows the secret {path} among the values"));
                // What the checker sends back holds no secret among the values.
                remove_at(&mut values, path);
            }
        }

        let stale = json!({"base_revision": format!("{}-stale", got.revision), "values": values});
        match self.raw.json("PUT", "/v1/settings", &stale).await {
            Ok((409, _)) => {}
            Ok((status, body)) => wrong.push(format!(
                "a stale base_revision: {status} {}, not 409",
                code(&body)
            )),
            Err(e) => wrong.push(format!("a stale PUT: {e}")),
        }

        if let Some((name, bad)) = invalid_value(&schema, &secrets) {
            let mut bad_values = values.clone();
            if let Some(object) = bad_values.as_object_mut() {
                object.insert(name.clone(), bad);
            }
            let put = json!({"base_revision": got.revision, "values": bad_values});
            match self.raw.json("PUT", "/v1/settings", &put).await {
                Ok((422, body)) => {
                    let path = body["error"]["problems"][0]["path"]
                        .as_str()
                        .or(body["error"]["field"].as_str())
                        .unwrap_or("");
                    if path.is_empty() {
                        wrong.push(format!("the invalid {name}: 422 without a path"));
                    }
                }
                Ok((status, body)) => wrong.push(format!(
                    "a value of the wrong type for {name}: {status} {}, not 422",
                    code(&body)
                )),
                Err(e) => wrong.push(format!("an invalid PUT: {e}")),
            }
        }

        let (put_values, put_secrets) = match &self.settings {
            Some(file) => (
                file["values"].clone(),
                file["secrets"].as_object().cloned().unwrap_or_default(),
            ),
            None => {
                let mut set = Map::new();
                if let Some(first) = secrets.first() {
                    set.insert(first.clone(), json!(TEST_SECRET));
                }
                (values.clone(), set)
            }
        };
        let (hellos, before) = {
            let seen = self.state.seen();
            (seen.accepted(), seen.hellos.len())
        };
        let put_at = Instant::now();
        let put = json!({"base_revision": got.revision, "values": put_values,
            "secrets": put_secrets});
        match self.raw.json("PUT", "/v1/settings", &put).await {
            Ok((200, _)) => {}
            Ok((status, body)) => {
                wrong.push(format!(
                    "the PUT: {status} {} {}",
                    code(&body),
                    body["error"]["message"].as_str().unwrap_or("")
                ));
                return Fail(list(&wrong));
            }
            Err(e) => return Fail(format!("the PUT: {e}")),
        }
        match self.client.settings().await {
            Ok(after) => {
                let shown = serde_json::to_string(&after.values).unwrap_or_default();
                for (name, value) in &put_secrets {
                    if !after.secrets_set.iter().any(|s| s.as_str() == name) {
                        wrong.push(format!("the secret {name} set isn't in secrets_set"));
                    }
                    if value.as_str().is_some_and(|v| shown.contains(v)) {
                        wrong.push(format!("the secret {name} shows among the values"));
                    }
                }
            }
            Err(e) => wrong.push(format!("GET after the PUT: {e}")),
        }
        let followed = self
            .state
            .wait_for(HELLO_AFTER_PUT, |s| s.accepted() > hellos)
            .await;
        if !followed {
            wrong.push(no_hello_after(&self.state.seen(), before));
        }
        let early = early(&self.state.seen(), put_at);
        if !early.is_empty() {
            wrong.push(format!(
                "{} scan reports came before the hello that declares their scope: {}",
                early.len(),
                list(&early)
            ));
        }
        if wrong.is_empty() {
            Pass(format!(
                "GET withholds {} secret{}; 409, 422 with a path; the PUT set {}, and a hello followed",
                secrets.len(),
                if secrets.len() == 1 { "" } else { "s" },
                if put_secrets.is_empty() {
                    "no secret (the schema has none)".to_owned()
                } else {
                    put_secrets.keys().cloned().collect::<Vec<_>>().join(", ")
                }
            ))
        } else {
            Fail(list(&wrong))
        }
    }

    /// Check 5: `test.ping`: `202`, then an outcome with `result.pong`.
    pub(crate) async fn ping(&self) -> Verdict {
        let id = request_id();
        match self.raw.json("POST", "/v1/requests", &ping(&id)).await {
            Ok((202, _)) => {}
            Ok((status, body)) => return Fail(format!("{status} {}, not 202", code(&body))),
            Err(e) => return Fail(e),
        }
        match self.outcome(&id, OUTCOME_WITHIN).await {
            Some(o) if !o["result"]["pong"].is_null() => Pass("202, then pong".to_owned()),
            Some(o) => Fail(format!("an outcome without result.pong: {o}")),
            None => Fail(format!("no outcome within {} s", OUTCOME_WITHIN.as_secs())),
        }
    }

    /// Checks 6 and 7: `test.echo` twice with the same key, and once more after its outcome: one
    /// execution, `echo-1`, and identical answers. Then 7: the same key with another payload
    /// gets `409`, and the same action with its keys in another order doesn't.
    pub(crate) async fn echo_and_conflict(&self) -> (Verdict, Verdict) {
        let k = key();
        let action = echo(&k, "once");
        let first = self.raw.json("POST", "/v1/actions", &action).await;
        let second = self.raw.json("POST", "/v1/actions", &action).await;
        let six = 'six: {
            let mut wrong = Vec::new();
            match &first {
                Ok((202, _)) => {}
                Ok((status, body)) => {
                    break 'six Fail(format!("the first: {status} {body}, not 202"));
                }
                Err(e) => break 'six Fail(format!("the first: {e}")),
            }
            match &second {
                Ok((200, body)) if matches!(body["status"].as_str(), Some("pending" | "final")) => {
                }
                Ok((status, body)) => wrong.push(format!(
                    "the second, with the same key: {status} {}, not 200 pending or final",
                    body["status"].as_str().unwrap_or(code(body))
                )),
                Err(e) => wrong.push(format!("the second: {e}")),
            }
            let Some(outcome) = self.outcome(&k, OUTCOME_WITHIN).await else {
                break 'six Fail(format!("no outcome within {} s", OUTCOME_WITHIN.as_secs()));
            };
            let third = self.raw.json("POST", "/v1/actions", &action).await;
            // An execution the second call started would push its own outcome.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let outcomes = self.state.seen().outcome(&k);
            let receipts: Vec<String> = outcomes
                .iter()
                .map(|o| {
                    o["receipt"]["external_id"]
                        .as_str()
                        .unwrap_or("none")
                        .to_owned()
                })
                .collect();
            if receipts != ["echo-1"] {
                wrong.push(format!(
                    "{} execution{}: {}",
                    receipts.len(),
                    if receipts.len() == 1 { "" } else { "s" },
                    receipts.join(", ")
                ));
            }
            match third {
                Ok((200, body))
                    if body["status"] == "final"
                        && body["outcome"]["receipt"] == outcome["receipt"]
                        && body["outcome"]["status"] == outcome["status"] => {}
                Ok((status, body)) => wrong.push(format!(
                    "the third, after the outcome: {status} {body}, not the outcome again"
                )),
                Err(e) => wrong.push(format!("the third: {e}")),
            }
            if wrong.is_empty() {
                Pass("one execution, echo-1; the same answer each time".to_owned())
            } else {
                Fail(list(&wrong))
            }
        };

        let mut wrong = Vec::new();
        let mut other = action.clone();
        other["payload"]["text"] = json!("another payload");
        match self.raw.json("POST", "/v1/actions", &other).await {
            Ok((409, _)) => {}
            Ok((status, body)) => wrong.push(format!(
                "the same key with another payload: {status} {}, not 409",
                code(&body)
            )),
            Err(e) => wrong.push(e),
        }
        match self
            .raw
            .call("POST", "/v1/actions", Some(reordered(&action)), Auth::Right)
            .await
        {
            // A 202 runs it again: check 6's to judge, not a conflict.
            Ok((200 | 202, _)) => {}
            Ok((status, body)) => wrong.push(format!(
                "the same action with its keys in another order: {status} {}",
                code(&body)
            )),
            Err(e) => wrong.push(e),
        }
        let seven = if wrong.is_empty() {
            Pass("409 for another payload; none for the same in another key order".to_owned())
        } else {
            Fail(list(&wrong))
        };
        (six, seven)
    }

    /// Check 8: An action whose deadline has passed gets `422 expired`.
    pub(crate) async fn expired(&self) -> Verdict {
        let mut action = echo(&key(), "late");
        action["deadline"] = json!(at(-60));
        self.refused(&action, "expired").await
    }

    /// Check 9: An action with an undeclared precondition gets `422 unsupported_precondition`.
    pub(crate) async fn precondition(&self) -> Verdict {
        let mut action = echo(&key(), "checked");
        action["preconditions"] = json!({"exists": true});
        self.refused(&action, "unsupported_precondition").await
    }

    async fn refused(&self, action: &Value, want: &str) -> Verdict {
        match self.raw.json("POST", "/v1/actions", action).await {
            Ok((422, body)) if code(&body) == want => Pass(format!("422 {want}")),
            Ok((status, body)) => Fail(format!(
                "{status} {}, not 422 {want}",
                if code(&body).is_empty() {
                    body["status"].as_str().unwrap_or("")
                } else {
                    code(&body)
                }
            )),
            Err(e) => Fail(e),
        }
    }

    /// Check 10: `GET /v1/actions/{key}` for a key never sent gets `404`.
    pub(crate) async fn never_sent(&self) -> Verdict {
        match self
            .raw
            .call("GET", &format!("/v1/actions/{}", key()), None, Auth::Right)
            .await
        {
            Ok((404, body)) if code(&body) == "not_found" => Pass("404 not_found".to_owned()),
            Ok((status, body)) => Fail(format!("{status} {}, not 404 not_found", code(&body))),
            Err(e) => Fail(e),
        }
    }

    /// Sends a `scan` request and waits for its outcome. Its id, or why not.
    async fn scan(&self) -> Result<String, String> {
        let id = request_id();
        let request = json!({"request_id": id, "kind": "scan", "params": {},
            "deadline": at(120)});
        match self.raw.json("POST", "/v1/requests", &request).await {
            Ok((202, _)) => {}
            Ok((status, body)) => {
                return Err(format!("the scan request: {status} {}", code(&body)));
            }
            Err(e) => return Err(format!("the scan request: {e}")),
        }
        match self.outcome(&id, Duration::from_secs(120)).await {
            Some(o) if o["status"] == "completed" => Ok(id),
            Some(o) => Err(format!("the scan's outcome: {}", o["status"])),
            None => Err("no outcome for the scan within 120 s".to_owned()),
        }
    }

    /// Check 12: A `scan` request: events and scan reports arrive, every declared scope is
    /// reported, each report comes after its events, and every event validates.
    pub(crate) async fn scan_request(&self) -> Verdict {
        if !self.configured() {
            return NotRun(format!(
                "the bridge isn't configured ({}): give it --settings",
                self.current().state
            ));
        }
        let id = match self.scan().await {
            Ok(id) => id,
            Err(e) => return Fail(e),
        };
        let current = self.current();
        let seen = self.state.seen();
        let mut wrong = Vec::new();
        let ours: Vec<(usize, &ReportSeen)> = seen
            .reports
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.report.request_id.as_ref().map(|r| r.to_string()) == Some(id.clone())
            })
            .collect();
        let ties = seen.ties();
        let missing: Vec<String> = current
            .scopes
            .iter()
            .filter(|s| s.interval_seconds.is_some())
            .map(|s| s.id.to_string())
            .filter(|scope| {
                !ours
                    .iter()
                    .any(|(_, r)| r.report.scope.to_string() == *scope)
            })
            .collect();
        if !missing.is_empty() {
            wrong.push(format!("no report for {}", list(&missing)));
        }
        let mut events = 0;
        for (index, r) in &ours {
            let scan = r.report.scan_id.to_string();
            let theirs: Vec<_> = seen
                .deliveries
                .iter()
                .zip(&ties)
                .filter(|(_, tie)| **tie == Some(*index))
                .map(|(d, _)| d)
                .collect();
            let after = theirs.iter().filter(|d| d.seq > r.seq).count();
            let before = theirs.len() - after;
            events += before;
            if after > 0 {
                wrong.push(format!(
                    "{scan} ({}) came before {after} of its events",
                    r.report.scope
                ));
            } else if r.report.status == ScanStatus::Complete
                && before < usize::try_from(r.report.events).unwrap_or(usize::MAX)
            {
                wrong.push(format!(
                    "{scan} ({}) says {} events, {before} came before it",
                    r.report.scope, r.report.events
                ));
            }
        }
        if !seen.refused_events.is_empty() {
            wrong.push(format!(
                "{} events don't validate (SPEC §10): {}",
                seen.refused_count,
                list(&seen.refused_events)
            ));
        }
        let refused: Vec<String> = seen
            .refused_reports
            .iter()
            .map(|(_, w)| w.clone())
            .collect();
        if !refused.is_empty() {
            wrong.push(format!("reports refused: {}", list(&refused)));
        }
        if wrong.is_empty() {
            Pass(format!(
                "{} reported, {}, each before its report",
                plural(ours.len(), "scope", "scopes"),
                plural(events, "event", "events")
            ))
        } else {
            Fail(list(&wrong))
        }
    }

    /// Check 13: A second `scan`: every two complete reports of a scope whose windows overlap give
    /// the same ids for what is in the overlap, with no spurious edits.
    pub(crate) async fn stable_ids(&self) -> Verdict {
        if !self.configured() {
            return NotRun(format!(
                "the bridge isn't configured ({}): give it --settings",
                self.current().state
            ));
        }
        if let Err(e) = self.scan().await {
            return Fail(e);
        }
        let (compared, wrong) = compare_overlaps(&self.state.seen());
        if !wrong.is_empty() {
            Fail(list(&wrong))
        } else if compared == 0 {
            Pass("no event lay where two complete reports overlap: nothing to compare".to_owned())
        } else {
            Pass(format!(
                "{compared} events where complete reports overlap, the same ids and content"
            ))
        }
    }

    /// Check 14: Pushes answered `503` and `429` come again, after their backoff, and nothing is
    /// lost. A configured bridge is asked to scan; one that isn't, to ping.
    pub(crate) async fn retries(&self) -> Verdict {
        let first = self.state.seen().pushes.len();
        self.state
            .script("/v1/scans", &[(503, None), (429, Some(2))]);
        self.state.script("/v1/outcomes", &[(503, None)]);
        self.state.script("/v1/events", &[(503, None)]);
        let id = request_id();
        let configured = self.configured();
        let request = if configured {
            json!({"request_id": id, "kind": "scan", "params": {}, "deadline": at(120)})
        } else {
            ping(&id)
        };
        let sent = self.raw.json("POST", "/v1/requests", &request).await;
        let done = match sent {
            Ok((202, _)) => {
                self.state
                    .wait_for(RETRIES_WITHIN, |s| {
                        !s.outcome(&id).is_empty()
                            && s.pushes[first..]
                                .iter()
                                .all(|p| p.status == 200 || redelivered(s, p))
                    })
                    .await
            }
            Ok((status, body)) => return Fail(format!("the request: {status} {}", code(&body))),
            Err(e) => return Fail(e),
        };
        for path in ["/v1/scans", "/v1/outcomes", "/v1/events"] {
            self.state.script(path, &[]);
        }
        let seen = self.state.seen();
        let mut wrong = Vec::new();
        let mut refused = 0;
        for (i, p) in seen.pushes.iter().enumerate().skip(first) {
            if p.status == 200 {
                continue;
            }
            refused += 1;
            let again = seen.pushes[i + 1..]
                .iter()
                .find(|q| q.path == p.path && q.ids.iter().any(|id| p.ids.contains(id)));
            let floor = if p.status == 429 { 2.0 } else { 0.8 };
            match again {
                None => wrong.push(format!(
                    "{} {} answered {} never came again",
                    p.ids.len(),
                    p.path.trim_start_matches("/v1/"),
                    p.status
                )),
                Some(q) => {
                    let gap = q.at.duration_since(p.at).as_secs_f64();
                    if gap < floor - 0.05 {
                        wrong.push(format!(
                            "{} answered {} came again after {gap:.2} s, before {floor} s",
                            p.path.trim_start_matches("/v1/"),
                            p.status
                        ));
                    }
                }
            }
        }
        if !done && wrong.is_empty() {
            wrong.push(format!(
                "within {} s the {} and what was refused didn't all come",
                RETRIES_WITHIN.as_secs(),
                if configured {
                    "scan's outcome"
                } else {
                    "ping's outcome"
                }
            ));
        }
        if refused == 0 {
            wrong.push("nothing was pushed to refuse".to_owned());
        }
        if wrong.is_empty() {
            Pass(format!(
                "{} refused with 503 or 429, each sent again after its backoff; nothing lost",
                plural(refused, "push", "pushes")
            ))
        } else {
            Fail(list(&wrong))
        }
    }
}

/// The reports refused since `put` for a scope the hello then current didn't declare: made
/// under the new settings, before the hello that declares them.
fn early(seen: &Seen, put: Instant) -> Vec<String> {
    seen.undeclared
        .iter()
        .filter(|(when, _)| *when >= put)
        .map(|(_, why)| why.clone())
        .collect()
}

/// Why no hello followed the `PUT`: the ones that came since the `before`th were refused, or
/// none came.
fn no_hello_after(seen: &Seen, before: usize) -> String {
    let refused: Vec<String> = seen
        .hellos
        .get(before..)
        .unwrap_or_default()
        .iter()
        .filter_map(|h| h.outcome.as_ref().err())
        .flatten()
        .cloned()
        .collect();
    if refused.is_empty() {
        format!(
            "no new hello within {} s of the PUT",
            HELLO_AFTER_PUT.as_secs()
        )
    } else {
        format!("the hello after the PUT is invalid: {}", list(&refused))
    }
}

/// Whether all that `p` held came again, in one push or several, and was taken.
fn redelivered(seen: &Seen, p: &crate::daemon::PushSeen) -> bool {
    let taken: Vec<&crate::daemon::PushSeen> = seen
        .pushes
        .iter()
        .filter(|q| q.status == 200 && q.path == p.path && q.at > p.at)
        .collect();
    p.ids
        .iter()
        .all(|id| taken.iter().any(|q| q.ids.contains(id)))
}

/// The value at a dotted path: `api_token`, or `auth.token` in a group.
fn value_at<'a>(values: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(values, |v, name| v.get(name))
        .filter(|v| !v.is_null())
}

/// Removes the value at a dotted path.
fn remove_at(values: &mut Value, path: &str) {
    let (parent, name) = match path.rsplit_once('.') {
        Some((parent, name)) => (
            parent
                .split('.')
                .try_fold(&mut *values, |v, n| v.get_mut(n)),
            name,
        ),
        None => (Some(values), path),
    };
    if let Some(Value::Object(object)) = parent {
        object.remove(name);
    }
}

/// A value of the wrong type for a top-level property that isn't a secret: a number for a
/// string, a string for the rest.
fn invalid_value(schema: &Value, secrets: &[String]) -> Option<(String, Value)> {
    let properties = schema.get("properties")?.as_object()?;
    properties.iter().find_map(|(name, property)| {
        if secrets.contains(name) {
            return None;
        }
        match property.get("type")?.as_str()? {
            "string" => Some((name.clone(), json!(12345))),
            other => Some((
                name.clone(),
                json!(format!("armageddon-check: not a {other}")),
            )),
        }
    })
}

/// `value` with each object's keys in reverse order, at every depth.
fn reordered(value: &Value) -> Vec<u8> {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().rev().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(v, out);
                }
                out.push('}');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out.into_bytes()
}

/// Check 13's comparison: per scope, every two complete reports whose windows overlap must
/// have delivered the same ids for the events in the overlap, with the same content. How many
/// events were compared, and what differs.
pub(crate) fn compare_overlaps(seen: &Seen) -> (usize, Vec<String>) {
    let mut by_report: BTreeMap<usize, Vec<&crate::daemon::Delivery>> = BTreeMap::new();
    for (d, tie) in seen.deliveries.iter().zip(seen.ties()) {
        if let Some(report) = tie {
            by_report.entry(report).or_default().push(d);
        }
    }
    let complete: Vec<(usize, &ReportSeen)> = seen
        .reports
        .iter()
        .enumerate()
        .filter(|(_, r)| r.report.status == ScanStatus::Complete)
        .collect();
    let mut compared = 0;
    let mut wrong = Vec::new();
    for (i, (ia, a)) in complete.iter().enumerate() {
        for (ib, b) in &complete[i + 1..] {
            if a.report.scope != b.report.scope {
                continue;
            }
            let from = a
                .report
                .window
                .from()
                .as_jiff()
                .max(b.report.window.from().as_jiff());
            let to = a
                .report
                .window
                .to()
                .as_jiff()
                .min(b.report.window.to().as_jiff());
            if from >= to {
                continue;
            }
            let inside = |r: usize| -> BTreeMap<String, u64> {
                by_report
                    .get(&r)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.occurred_at >= from && d.occurred_at < to)
                    .map(|d| (d.id.clone(), d.content))
                    .collect()
            };
            let (left, right) = (inside(*ia), inside(*ib));
            let l: BTreeSet<&String> = left.keys().collect();
            let r: BTreeSet<&String> = right.keys().collect();
            if l != r {
                let only = |x: &BTreeSet<&String>, y: &BTreeSet<&String>| -> Vec<String> {
                    x.difference(y).map(|s| (*s).clone()).collect()
                };
                wrong.push(format!(
                    "{} in [{from}, {to}): {} sent {} and {} sent {}",
                    a.report.scope,
                    a.report.scan_id,
                    list(&only(&l, &r)),
                    b.report.scan_id,
                    list(&only(&r, &l))
                ));
                continue;
            }
            for (id, content) in &left {
                compared += 1;
                if right.get(id) != Some(content) {
                    wrong.push(format!(
                        "{id}: {} and {} differ in its text, title or deleted (a spurious edit)",
                        a.report.scan_id, b.report.scan_id
                    ));
                }
            }
        }
    }
    (compared, wrong)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::daemon::Delivery;

    fn report(seq: u64, scan_id: &str, scope: &str, from: &str, to: &str) -> ReportSeen {
        let report = serde_json::from_value(json!({
            "scan_id": scan_id, "scope": scope, "status": "complete", "events": 1,
            "window": {"from": format!("2026-12-15T{from}:00Z"), "to": format!("2026-12-15T{to}:00Z")},
            "started_at": "2026-12-15T11:00:00Z", "finished_at": "2026-12-15T11:00:01Z"
        }))
        .unwrap();
        ReportSeen { seq, report }
    }

    fn delivery(seq: u64, id: &str, scan_id: Option<&str>, at: &str, text: &str) -> Delivery {
        Delivery {
            seq,
            id: id.to_owned(),
            scan_id: scan_id.map(str::to_owned),
            scope: Some("dms".to_owned()),
            occurred_at: format!("2026-12-15T{at}:00Z").parse().unwrap(),
            content: crate::daemon::content_hash(&json!({"text": text})),
        }
    }

    #[test]
    fn a_report_for_a_scope_the_hello_doesnt_declare_is_refused_and_counts_after_a_put() {
        let mut seen = Seen::default();
        let hello = serde_json::from_value(json!({
            "protocol": "1.0", "bridge": {"name": "Test", "version": "0.1.0"},
            "base_url": "http://127.0.0.1:9", "system": "slack", "state": "ok",
            "scopes": [{"id": "dms", "label": "DMs", "kind": "search", "interval_seconds": 300}],
            "event_kinds": ["message.dm"], "action_kinds": [], "request_kinds": []
        }))
        .unwrap();
        seen.hellos.push(crate::daemon::HelloSeen {
            at: Instant::now(),
            outcome: Ok(hello),
        });
        let item = |scan_id: &str, scope: &str| {
            json!({"scan_id": scan_id, "scope": scope, "status": "complete", "events": 0,
                "window": {"from": "2026-12-15T10:00:00Z", "to": "2026-12-15T10:10:00Z"},
                "started_at": "2026-12-15T11:00:00Z", "finished_at": "2026-12-15T11:00:01Z"})
        };
        let before = Instant::now();
        crate::daemon::scans(&mut seen, &[item("s-1", "mentions")]).unwrap();
        let put = Instant::now();
        let (answer, _) =
            crate::daemon::scans(&mut seen, &[item("s-2", "dms"), item("s-3", "mentions")])
                .unwrap();
        assert_eq!(answer["accepted"], 1);
        assert_eq!(answer["rejected"][0]["index"], 1);
        assert_eq!(seen.reports.len(), 1);
        assert_eq!(early(&seen, before).len(), 2);
        assert_eq!(
            early(&seen, put),
            [
                "s-3 (mentions): mentions is not a scope of the current hello; it won't be sent again"
            ]
        );
        // A report refused for itself isn't one made too early.
        let mut bad = item("s-4", "mentions");
        bad["status"] = json!("failed");
        crate::daemon::scans(&mut seen, &[bad]).unwrap();
        assert_eq!(seen.refused_reports.len(), 3);
        assert_eq!(early(&seen, put).len(), 1);
    }

    #[test]
    fn a_refused_hello_after_the_put_is_named_with_its_problems() {
        let mut seen = Seen::default();
        let hello = |outcome| crate::daemon::HelloSeen {
            at: Instant::now(),
            outcome,
        };
        seen.hellos
            .push(hello(Err(vec!["before: the PUT".to_owned()])));
        assert_eq!(
            no_hello_after(&seen, 1),
            "no new hello within 30 s of the PUT"
        );
        seen.hellos
            .push(hello(Err(vec!["scopes[0].id: too long".to_owned()])));
        assert_eq!(
            no_hello_after(&seen, 1),
            "the hello after the PUT is invalid: scopes[0].id: too long"
        );
        assert_eq!(
            no_hello_after(&seen, 9),
            "no new hello within 30 s of the PUT"
        );
    }

    #[test]
    fn a_refused_push_counts_as_sent_again_when_its_items_come_in_several() {
        let at = Instant::now();
        let push = |after: u64, ids: &[&str], status: u16| crate::daemon::PushSeen {
            at: at + Duration::from_millis(after),
            path: "/v1/scans".to_owned(),
            ids: ids.iter().map(|s| (*s).to_owned()).collect(),
            status,
        };
        let mut seen = Seen::default();
        seen.pushes = vec![
            push(0, &["s-1", "s-2"], 503),
            push(1000, &["s-1"], 200),
            push(1100, &["s-3"], 503),
        ];
        assert!(!redelivered(&seen, &seen.pushes[0].clone()));
        seen.pushes.push(push(1200, &["s-2", "s-3"], 200));
        assert!(redelivered(&seen, &seen.pushes[0].clone()));
        // What came before the refusal doesn't count.
        seen.pushes.insert(0, push(0, &["s-9"], 200));
        seen.pushes.push(push(1300, &["s-9"], 503));
        assert!(!redelivered(&seen, &seen.pushes[5].clone()));
    }

    #[test]
    fn an_event_is_tied_by_its_scan_id_or_else_to_the_next_report_of_its_scope() {
        let mut seen = Seen::default();
        seen.reports = vec![
            report(2, "s-1", "dms", "10:00", "10:10"),
            report(4, "s-2", "mentions", "10:00", "10:10"),
            report(5, "s-3", "dms", "10:05", "10:15"),
        ];
        seen.deliveries = vec![
            delivery(1, "a", Some("s-3"), "10:06", "x"),
            delivery(1, "b", None, "10:06", "x"),
            delivery(3, "c", None, "10:06", "x"),
            delivery(6, "d", None, "10:06", "x"),
            delivery(6, "e", Some("s-9"), "10:06", "x"),
        ];
        assert_eq!(seen.ties(), [Some(2), Some(0), Some(2), None, None]);
    }

    #[test]
    fn overlapping_reports_must_agree_on_ids_and_content_in_the_overlap() {
        let two = |second: Vec<Delivery>| {
            let mut seen = Seen::default();
            seen.reports = vec![
                report(2, "s-1", "dms", "10:00", "10:10"),
                report(4, "s-2", "dms", "10:05", "10:15"),
                // Another scope's report over the same window is never compared.
                report(5, "s-3", "mentions", "10:00", "10:15"),
            ];
            seen.deliveries = vec![
                delivery(1, "early", None, "10:01", "x"),
                delivery(1, "a", None, "10:06", "x"),
            ];
            seen.deliveries.extend(second);
            compare_overlaps(&seen)
        };
        let same = two(vec![
            delivery(3, "a", None, "10:06", "x"),
            delivery(3, "late", None, "10:12", "y"),
        ]);
        assert_eq!(same, (1, Vec::new()));

        let (_, wrong) = two(vec![delivery(3, "a:s2", None, "10:06", "x")]);
        assert_eq!(wrong.len(), 1);
        assert!(
            wrong[0].contains("s-1 sent a and s-2 sent a:s2"),
            "{wrong:?}"
        );

        let (_, wrong) = two(vec![delivery(3, "a", None, "10:06", "edited")]);
        assert_eq!(wrong.len(), 1);
        assert!(wrong[0].starts_with("a: s-1 and s-2 differ"), "{wrong:?}");

        let (_, wrong) = two(Vec::new());
        assert!(
            wrong[0].ends_with("s-1 sent a and s-2 sent nothing"),
            "{wrong:?}"
        );
    }
}
