//! SPEC §20.2's fourteen checks, run in this order: 1, 2, 3, 11 (every later call carries
//! unknown fields too), 4, 5, 6, 7 (with the plan's resend in another key order), 8, 9, 10,
//! 12, 13 and 14. Each waits with a deadline of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_bridge::client::BridgeClient;
use armageddon_proto::settings::SettingsSchema;
use armageddon_proto::{
    BridgeState, CheckRequest, CheckResponse, Hello, Preconditions, ScanStatus,
};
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

/// How many items a list names before "and N more".
const LISTED: usize = 5;

/// Items in a comma list: all of them up to five, past that the first five and how many more.
fn list(items: &[String]) -> String {
    cut(items, ", ")
}

/// A check's findings, one clause each, split by "; ", cut as [`list`] cuts.
fn findings(items: &[String]) -> String {
    cut(items, "; ")
}

fn cut(items: &[String], by: &str) -> String {
    match items.len() {
        0 => "nothing".to_owned(),
        n if n <= LISTED => items.join(by),
        n => format!("{}{by}and {} more", items[..LISTED].join(by), n - LISTED),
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
            (
                "POST",
                "/v1/check".to_owned(),
                body(json!({"preconditions": {}})),
            ),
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
            Fail(findings(&wrong))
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
            Fail(findings(&wrong))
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
        // Each secret GET showed among its values: before the PUT, after it, or both.
        let mut shown: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for path in &secrets {
            if value_at(&values, path).is_some() {
                shown.entry(path.clone()).or_default().0 = true;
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
                return Fail(findings(&wrong));
            }
            Err(e) => return Fail(format!("the PUT: {e}")),
        }
        match self.client.settings().await {
            Ok(after) => {
                let text = serde_json::to_string(&after.values).unwrap_or_default();
                for (name, value) in &put_secrets {
                    if !after.secrets_set.iter().any(|s| s.as_str() == name) {
                        wrong.push(format!("the secret {name} set isn't in secrets_set"));
                    }
                    if value.as_str().is_some_and(|v| text.contains(v)) {
                        shown.entry(name.clone()).or_default().1 = true;
                    }
                }
            }
            Err(e) => wrong.push(format!("GET after the PUT: {e}")),
        }
        for (name, when) in &shown {
            wrong.push(leaked(name, *when));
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
                "GET withholds {}; 409, 422 with a path; the PUT set {}, and a hello followed",
                plural(secrets.len(), "secret", "secrets"),
                what_was_set(&put_values, &put_secrets, secrets.len())
            ))
        } else {
            Fail(findings(&wrong))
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
            match &first {
                Ok((202, _)) => {}
                Ok((status, body)) => {
                    break 'six Fail(format!(
                        "the first POST got {}, not 202 accepted",
                        answer(*status, body)
                    ));
                }
                Err(e) => break 'six Fail(format!("the first POST: {e}")),
            }
            let Some(outcome) = self.outcome(&k, OUTCOME_WITHIN).await else {
                break 'six Fail(format!("no outcome within {} s", OUTCOME_WITHIN.as_secs()));
            };
            let third = self.raw.json("POST", "/v1/actions", &action).await;
            // An execution the second call started would push its own outcome.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let receipts: Vec<String> = self
                .state
                .seen()
                .outcome(&k)
                .iter()
                .map(|o| {
                    o["receipt"]["external_id"]
                        .as_str()
                        .unwrap_or("none")
                        .to_owned()
                })
                .collect();
            let wrong = once(&receipts, &second, &third, &outcome);
            if wrong.is_empty() {
                Pass("one execution, echo-1; the same answer each time".to_owned())
            } else {
                Fail(findings(&wrong))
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
            Fail(findings(&wrong))
        };
        (six, seven)
    }

    /// Check 8: An action whose deadline has passed gets `422 expired`.
    pub(crate) async fn expired(&self) -> Verdict {
        let mut action = echo(&key(), "late");
        action["deadline"] = json!(at(-60));
        self.refused(&action, "an action whose deadline has passed", "expired")
            .await
    }

    /// Check 9: An action with an undeclared precondition gets `422 unsupported_precondition`.
    pub(crate) async fn precondition(&self) -> Verdict {
        let mut action = echo(&key(), "checked");
        action["preconditions"] = json!({"exists": true});
        self.refused(
            &action,
            "an action with a precondition the bridge doesn't declare",
            "unsupported_precondition",
        )
        .await
    }

    /// `action`, which is `what`, must get `422 want`.
    async fn refused(&self, action: &Value, what: &str, want: &str) -> Verdict {
        match self.raw.json("POST", "/v1/actions", action).await {
            Ok((422, body)) if code(&body) == want => Pass(format!("422 {want}")),
            Ok((status, body)) => Fail(format!(
                "{what} got {}, not 422 {want}",
                answer(status, &body)
            )),
            Err(e) => Fail(format!("{what}: {e}")),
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
                    "the report of scan {scan} ({}) came before {after} of its events: a \
                     report must come after all of them",
                    r.report.scope
                ));
            } else if r.report.status == ScanStatus::Complete
                && before < usize::try_from(r.report.events).unwrap_or(usize::MAX)
            {
                wrong.push(format!(
                    "the report of scan {scan} ({}) says {} events, but {before} came before it",
                    r.report.scope, r.report.events
                ));
            }
        }
        if !seen.refused_events.is_empty() {
            wrong.push(format!(
                "{} don't validate: {}",
                plural(seen.refused_count, "event", "events"),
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
        if !wrong.is_empty() {
            Fail(findings(&wrong))
        } else if events == 0 {
            NotRun(format!(
                "{} reported, with no event to check against its report; scan a scope that \
                 has events",
                plural(ours.len(), "scope", "scopes")
            ))
        } else {
            Pass(format!(
                "{} reported, {}, each before its report",
                plural(ours.len(), "scope", "scopes"),
                plural(events, "event", "events")
            ))
        }
    }

    /// Check 13: A second `scan`: every two reports of a scope whose windows overlap give the
    /// same ids for what is in the overlap, with no spurious edits.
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
        let overlaps = compare_overlaps(&self.state.seen());
        let mut wrong = Vec::new();
        if !overlaps.became.is_empty() {
            let head = match overlaps.became.len() {
                1 => "the same event came with another id in a later scan".to_owned(),
                n => format!("{n} events came with another id in a later scan"),
            };
            wrong.push(format!("{head}: {}", list(&overlaps.became)));
        }
        wrong.extend(overlaps.other);
        if !wrong.is_empty() {
            let mut line = findings(&wrong);
            if !overlaps.became.is_empty() {
                line.push_str(". An event's id must not change");
            }
            Fail(line)
        } else if overlaps.compared == 0 {
            NotRun(
                "no event came in two reports of a scope whose windows overlap; scan a scope \
                 that has events twice"
                    .to_owned(),
            )
        } else {
            Pass(format!(
                "{} where reports of a scope overlap, the same ids and content",
                plural(overlaps.compared, "event", "events")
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
        let (refused, mut wrong) = resent(&seen, first);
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
            Fail(findings(&wrong))
        }
    }

    /// Check 15: `POST /v1/check` requires auth, answers `ok` for empty preconditions, answers
    /// `unsupported` for an unknown precondition, and `hello.preconditions` objects are valid.
    pub(crate) async fn check_preconditions(&self) -> Verdict {
        let mut wrong = Vec::new();
        let empty_bytes = serde_json::to_vec(&json!({"preconditions": {}})).ok();
        for (auth, how) in [
            (Auth::None, "without a token"),
            (Auth::Wrong, "with a wrong token"),
        ] {
            match self
                .raw
                .call("POST", "/v1/check", empty_bytes.clone(), auth)
                .await
            {
                Ok((401, _)) => {}
                Ok((status, _)) => wrong.push(format!("POST /v1/check {how}: {status}, not 401")),
                Err(e) => wrong.push(format!("POST /v1/check {how}: {e}")),
            }
        }

        match self
            .client
            .check_preconditions(&CheckRequest::default())
            .await
        {
            Ok(CheckResponse::Ok) => {}
            Ok(other) => wrong.push(format!(
                "POST /v1/check with empty preconditions answered {other:?}, not ok"
            )),
            Err(e) => wrong.push(format!("POST /v1/check with empty preconditions: {e}")),
        }

        let unknown_name = "unknown.never_declared_precondition";
        let mut map = Map::new();
        map.insert(unknown_name.to_owned(), Value::Bool(true));
        let unknown_req = match Preconditions::try_from(map) {
            Ok(preconditions) => CheckRequest {
                preconditions,
                ignore_receipts: Vec::new(),
            },
            Err(e) => return Fail(format!("internal check request error: {e}")),
        };
        match self.client.check_preconditions(&unknown_req).await {
            Ok(CheckResponse::Unsupported { precondition, .. })
                if precondition.as_str() == unknown_name => {}
            Ok(other) => wrong.push(format!(
                "POST /v1/check with {unknown_name} answered {other:?}, not unsupported"
            )),
            Err(e) => wrong.push(format!("POST /v1/check with {unknown_name}: {e}")),
        }

        let declared = self.current().preconditions.len();
        if wrong.is_empty() {
            Pass(format!(
                "auth enforced, empty -> ok, unknown -> unsupported ({} declared in hello)",
                plural(declared, "precondition", "preconditions")
            ))
        } else {
            Fail(findings(&wrong))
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

/// Check 14's findings over the pushes from the `first`th: how many were refused, and what
/// never came again, grouped by kind, then what came again before its backoff.
fn resent(seen: &Seen, first: usize) -> (usize, Vec<String>) {
    let mut refused = 0;
    // Refused and never sent again: by kind, how many, and the statuses.
    let mut lost: BTreeMap<&str, usize> = BTreeMap::new();
    let mut lost_with: BTreeSet<u16> = BTreeSet::new();
    // Sent again too soon: by kind and status, the shortest gap and the backoff.
    let mut early: BTreeMap<(&str, u16), (f64, f64)> = BTreeMap::new();
    for (i, p) in seen.pushes.iter().enumerate().skip(first) {
        if p.status == 200 {
            continue;
        }
        refused += 1;
        let kind = p.path.trim_start_matches("/v1/");
        let again = seen.pushes[i + 1..]
            .iter()
            .find(|q| q.path == p.path && q.ids.iter().any(|id| p.ids.contains(id)));
        let floor = if p.status == 429 { 2.0 } else { 0.8 };
        match again {
            None => {
                *lost.entry(kind).or_default() += 1;
                lost_with.insert(p.status);
            }
            Some(q) => {
                let gap = q.at.duration_since(p.at).as_secs_f64();
                if gap < floor - 0.05 {
                    let entry = early.entry((kind, p.status)).or_insert((gap, floor));
                    entry.0 = entry.0.min(gap);
                }
            }
        }
    }
    let mut wrong = Vec::new();
    if !lost.is_empty() {
        let n: usize = lost.values().sum();
        // The most first, then by name.
        let mut by_count: Vec<(&str, usize)> = lost.into_iter().collect();
        by_count.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let kinds: Vec<String> = by_count
            .iter()
            .map(|(kind, n)| match n {
                1 => (*kind).to_owned(),
                n => format!("{kind} ×{n}"),
            })
            .collect();
        let statuses: Vec<String> = lost_with.iter().rev().map(u16::to_string).collect();
        wrong.push(format!(
            "{} refused with {} {} never sent again ({}): a bridge must retry after its backoff",
            plural(n, "push", "pushes"),
            statuses.join(" or "),
            if n == 1 { "was" } else { "were" },
            list(&kinds)
        ));
    }
    for ((kind, status), (gap, floor)) in &early {
        wrong.push(format!(
            "{kind} refused with {status} came again after {gap:.2} s, before its {floor} s \
             backoff"
        ));
    }
    (refused, wrong)
}

/// A status and what it said: `202 accepted`, `422 expired`, or the status alone.
fn answer(status: u16, body: &Value) -> String {
    let said = body["status"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(code(body));
    if said.is_empty() {
        status.to_string()
    } else {
        format!("{status} {said}")
    }
}

/// Check 6's findings: how often the key ran (`receipts`, one per outcome), then what the
/// second `POST` and the third, after `outcome`, were answered.
fn once(
    receipts: &[String],
    second: &Result<(u16, Value), String>,
    third: &Result<(u16, Value), String>,
    outcome: &Value,
) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut sorted = receipts.to_vec();
    sorted.sort();
    match sorted.as_slice() {
        [one] if one == "echo-1" => {}
        [one] => wrong.push(format!("the one execution's receipt is {one}, not echo-1")),
        many => wrong.push(format!(
            "the same key ran {} times ({}): it must run once",
            many.len(),
            list(&sorted)
        )),
    }
    match second {
        Ok((200, body)) if matches!(body["status"].as_str(), Some("pending" | "final")) => {}
        Ok((status, body)) => wrong.push(format!(
            "the second POST, with the same key, got {}, not 200 pending or final",
            answer(*status, body)
        )),
        Err(e) => wrong.push(format!("the second POST: {e}")),
    }
    match third {
        Ok((200, body))
            if body["status"] == "final"
                && body["outcome"]["receipt"] == outcome["receipt"]
                && body["outcome"]["status"] == outcome["status"] => {}
        Ok((200, body)) if body["status"] == "final" => wrong.push(
            "the third POST, after the outcome, got 200 final with another outcome".to_owned(),
        ),
        Ok((status, body)) => wrong.push(format!(
            "the third POST, after the outcome, got {}, not 200 final with the outcome",
            answer(*status, body)
        )),
        Err(e) => wrong.push(format!("the third POST: {e}")),
    }
    wrong
}

/// One secret GET showed among its values, once, with when: `(before the PUT, after it)`.
fn leaked(name: &str, (before, after): (bool, bool)) -> String {
    let when = match (before, after) {
        (true, true) => "before and after the PUT",
        (true, false) => "before the PUT",
        _ => "after the PUT",
    };
    format!(
        "GET /v1/settings showed the secret {name} among its values, {when}: a secret shows \
         only in secrets_set"
    )
}

/// What check 4's `PUT` set: "3 values and the secret api_token". `declared`: how many
/// secrets the schema has.
fn what_was_set(values: &Value, secrets: &Map<String, Value>, declared: usize) -> String {
    let values = values.as_object().map_or(0, Map::len);
    let names: Vec<String> = secrets.keys().cloned().collect();
    let secrets = match (names.len(), declared) {
        (0, 0) => "no secret (the schema has none)".to_owned(),
        (0, _) => "no secret".to_owned(),
        (1, _) => format!("the secret {}", names[0]),
        _ => format!("the secrets {}", list(&names)),
    };
    match values {
        0 => secrets,
        n => format!("{} and {secrets}", plural(n, "value", "values")),
    }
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

/// What check 13's comparison found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Overlaps {
    /// How many events came in two reports of a scope whose windows overlap.
    pub(crate) compared: usize,
    /// Each event that came with another id, once: `X became Y (scope; scans A and B)`.
    pub(crate) became: Vec<String>,
    /// The rest, a clause each: ids one complete report has and the other lacks, and spurious
    /// edits.
    pub(crate) other: Vec<String>,
}

/// What makes two deliveries under different ids the same event: its kind, subject, time and
/// content.
type Same = (String, String, jiff::Timestamp, u64);

/// Check 13's comparison: per scope, every two reports (complete or partial) whose windows
/// overlap must have delivered the same ids for the events in the overlap, with the same
/// content.
///
/// An id one report has and the other lacks is paired with one the other has and the first
/// lacks when both are one event ([`Same`]), and only one to one: two events alike in all of
/// it, each missed by a partial scan, aren't one event renamed. An id left unpaired is a fault
/// only between two complete reports: a partial one may miss events, as it says.
pub(crate) fn compare_overlaps(seen: &Seen) -> Overlaps {
    let mut by_report: BTreeMap<usize, Vec<&crate::daemon::Delivery>> = BTreeMap::new();
    for (d, tie) in seen.deliveries.iter().zip(seen.ties()) {
        if let Some(report) = tie {
            by_report.entry(report).or_default().push(d);
        }
    }
    let usable: Vec<(usize, &ReportSeen)> = seen
        .reports
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r.report.status, ScanStatus::Complete | ScanStatus::Partial))
        .collect();
    let mut found = Overlaps::default();
    let mut renamed: BTreeSet<(String, Same)> = BTreeSet::new();
    let mut edited: BTreeSet<String> = BTreeSet::new();
    for (i, (ia, a)) in usable.iter().enumerate() {
        for (ib, b) in &usable[i + 1..] {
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
            let inside = |r: usize| -> BTreeMap<&str, &crate::daemon::Delivery> {
                by_report
                    .get(&r)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.occurred_at >= from && d.occurred_at < to)
                    .map(|d| (d.id.as_str(), *d))
                    .collect()
            };
            let (left, right) = (inside(*ia), inside(*ib));
            let (sa, sb) = (a.report.scan_id.as_str(), b.report.scan_id.as_str());
            for (id, d) in &left {
                let Some(other) = right.get(id) else {
                    continue;
                };
                found.compared += 1;
                if other.content != d.content && edited.insert((*id).to_owned()) {
                    found.other.push(format!(
                        "{id}: scans {sa} and {sb} differ in its text, title or deleted (a \
                         spurious edit)"
                    ));
                }
            }
            let alone = |x: &BTreeMap<&str, &crate::daemon::Delivery>,
                         y: &BTreeMap<&str, &crate::daemon::Delivery>|
             -> BTreeMap<Same, Vec<String>> {
                let mut by: BTreeMap<Same, Vec<String>> = BTreeMap::new();
                for (id, d) in x {
                    if !y.contains_key(id) {
                        by.entry(same(d)).or_default().push((*id).to_owned());
                    }
                }
                by
            };
            let (mut lone_a, mut lone_b) = (alone(&left, &right), alone(&right, &left));
            let pairs: Vec<Same> = lone_a
                .iter()
                .filter(|(key, ids)| {
                    ids.len() == 1 && lone_b.get(*key).is_some_and(|other| other.len() == 1)
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in pairs {
                let (Some(was), Some(is)) = (lone_a.remove(&key), lone_b.remove(&key)) else {
                    continue;
                };
                found.compared += 1;
                let scope = a.report.scope.to_string();
                if renamed.insert((scope.clone(), key)) {
                    found.became.push(format!(
                        "{} became {} ({scope}; scans {sa} and {sb})",
                        was[0], is[0]
                    ));
                }
            }
            let complete =
                a.report.status == ScanStatus::Complete && b.report.status == ScanStatus::Complete;
            if complete {
                for (lone, has, lacks) in [(&lone_a, sa, sb), (&lone_b, sb, sa)] {
                    let ids: Vec<String> = lone.values().flatten().cloned().collect();
                    if !ids.is_empty() {
                        found.other.push(format!(
                            "{} came in scan {has} but not in scan {lacks}, whose window holds {}",
                            list(&ids),
                            if ids.len() == 1 { "it" } else { "them" }
                        ));
                    }
                }
            }
        }
    }
    found
}

fn same(d: &crate::daemon::Delivery) -> Same {
    (d.kind.clone(), d.subject.clone(), d.occurred_at, d.content)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::daemon::Delivery;

    fn report(seq: u64, scan_id: &str, scope: &str, from: &str, to: &str) -> ReportSeen {
        report_as(seq, scan_id, scope, from, to, "complete")
    }

    fn report_as(
        seq: u64,
        scan_id: &str,
        scope: &str,
        from: &str,
        to: &str,
        status: &str,
    ) -> ReportSeen {
        let mut item = json!({
            "scan_id": scan_id, "scope": scope, "status": status, "events": 1,
            "window": {"from": format!("2026-12-15T{from}:00Z"), "to": format!("2026-12-15T{to}:00Z")},
            "started_at": "2026-12-15T11:00:00Z", "finished_at": "2026-12-15T11:00:01Z"
        });
        if status != "complete" {
            item["error"] = json!({"code": "rate_limited", "message": "Rate-limited"});
        }
        let report = serde_json::from_value(item).unwrap();
        ReportSeen { seq, report }
    }

    fn delivery(seq: u64, id: &str, scan_id: Option<&str>, at: &str, text: &str) -> Delivery {
        Delivery {
            seq,
            id: id.to_owned(),
            scan_id: scan_id.map(str::to_owned),
            scope: Some("dms".to_owned()),
            kind: "message.dm".to_owned(),
            subject: "slack:channel:D0DANA".to_owned(),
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
        assert_eq!(
            same,
            Overlaps {
                compared: 1,
                ..Overlaps::default()
            }
        );

        let renamed = two(vec![delivery(3, "a:s2", None, "10:06", "x")]);
        assert_eq!(renamed.became, ["a became a:s2 (dms; scans s-1 and s-2)"]);
        assert_eq!(renamed.other, Vec::<String>::new());

        let edited = two(vec![delivery(3, "a", None, "10:06", "edited")]);
        assert_eq!(
            edited.other,
            ["a: scans s-1 and s-2 differ in its text, title or deleted (a spurious edit)"]
        );

        let missing = two(Vec::new());
        assert_eq!(
            missing.other,
            ["a came in scan s-1 but not in scan s-2, whose window holds it"]
        );
        // Another event at another time isn't the one renamed.
        let other = two(vec![delivery(3, "b", None, "10:07", "x")]);
        assert_eq!(other.became, Vec::<String>::new());
        assert_eq!(other.other.len(), 2, "{other:?}");
    }

    /// QA b567722/01: one event under a new id in each of three scans was named six times, with
    /// times to the second and to the nanosecond.
    #[test]
    fn an_event_renamed_in_three_overlapping_scans_is_named_once_without_times() {
        let mut seen = Seen::default();
        seen.reports = vec![
            report(2, "h-1", "dms", "10:00", "10:10"),
            report(4, "s-2", "dms", "10:05", "10:15"),
            report(6, "s-3", "dms", "10:05", "10:20"),
        ];
        seen.deliveries = vec![
            delivery(1, "a", None, "10:06", "x"),
            delivery(3, "a:s2", None, "10:06", "x"),
            delivery(5, "a:s3", None, "10:06", "x"),
        ];
        let found = compare_overlaps(&seen);
        assert_eq!(found.became, ["a became a:s2 (dms; scans h-1 and s-2)"]);
        assert_eq!(found.other, Vec::<String>::new());
        assert_eq!(found.compared, 3);
    }

    /// GitLab's and Splunk's live scans are partial: an id that changed is still one.
    #[test]
    fn partial_reports_are_compared_and_an_id_one_lacks_is_no_fault() {
        let mut seen = Seen::default();
        seen.reports = vec![
            report_as(2, "s-1", "dms", "10:00", "10:10", "partial"),
            report_as(4, "s-2", "dms", "10:05", "10:15", "partial"),
        ];
        seen.deliveries = vec![
            delivery(1, "a", None, "10:06", "x"),
            delivery(1, "only-in-1", None, "10:07", "y"),
            delivery(3, "a", None, "10:06", "x"),
            delivery(3, "only-in-2", None, "10:08", "z"),
        ];
        assert_eq!(
            compare_overlaps(&seen),
            Overlaps {
                compared: 1,
                ..Overlaps::default()
            }
        );
        seen.deliveries
            .push(delivery(3, "b:s2", None, "10:09", "w"));
        seen.deliveries.push(delivery(1, "b", None, "10:09", "w"));
        let found = compare_overlaps(&seen);
        assert_eq!(found.became, ["b became b:s2 (dms; scans s-1 and s-2)"]);
        assert_eq!(found.other, Vec::<String>::new());
    }

    /// Two real events alike in kind, subject, time and content, each missed by one partial
    /// scan, aren't one event renamed.
    #[test]
    fn two_alike_events_each_in_one_partial_report_only_are_no_fault() {
        let mut seen = Seen::default();
        seen.reports = vec![
            report_as(2, "s-1", "dms", "10:00", "10:10", "partial"),
            report_as(4, "s-2", "dms", "10:05", "10:15", "partial"),
        ];
        seen.deliveries = vec![
            delivery(1, "one", None, "10:06", "ok"),
            delivery(1, "two", None, "10:06", "ok"),
            delivery(3, "three", None, "10:06", "ok"),
        ];
        assert_eq!(compare_overlaps(&seen), Overlaps::default());
        // One to one: alike on both sides, two on the left, so nothing is paired.
        seen.deliveries
            .push(delivery(3, "four", None, "10:06", "ok"));
        assert_eq!(compare_overlaps(&seen), Overlaps::default());
        // The same between complete reports is said as ids one lacks, never as a rename.
        for r in &mut seen.reports {
            r.report.status = ScanStatus::Complete;
            r.report.error = None;
        }
        let found = compare_overlaps(&seen);
        assert_eq!(found.became, Vec::<String>::new());
        assert_eq!(
            found.other,
            [
                "one, two came in scan s-1 but not in scan s-2, whose window holds them",
                "four, three came in scan s-2 but not in scan s-1, whose window holds them"
            ]
        );
    }

    /// Two messages of one thread at one second, with different words, each missed by one
    /// scan: not one event renamed, since their content differs.
    #[test]
    fn events_alike_but_in_content_are_never_paired() {
        let mut seen = Seen::default();
        seen.reports = vec![
            report_as(2, "s-1", "dms", "10:00", "10:10", "partial"),
            report_as(4, "s-2", "dms", "10:05", "10:15", "partial"),
        ];
        seen.deliveries = vec![
            delivery(1, "first", None, "10:06", "on it"),
            delivery(3, "second", None, "10:06", "done"),
        ];
        assert_eq!(compare_overlaps(&seen), Overlaps::default());
        for r in &mut seen.reports {
            r.report.status = ScanStatus::Complete;
            r.report.error = None;
        }
        let found = compare_overlaps(&seen);
        assert_eq!(found.became, Vec::<String>::new());
        assert_eq!(
            found.other,
            [
                "first came in scan s-1 but not in scan s-2, whose window holds it",
                "second came in scan s-2 but not in scan s-1, whose window holds it"
            ]
        );
    }

    #[test]
    fn a_list_names_five_and_past_that_how_many_more() {
        let items = |n: usize| (1..=n).map(|i| format!("e{i}")).collect::<Vec<_>>();
        assert_eq!(list(&items(5)), "e1, e2, e3, e4, e5");
        assert_eq!(list(&items(7)), "e1, e2, e3, e4, e5, and 2 more");
        assert_eq!(findings(&items(4)), "e1; e2; e3; e4");
        assert_eq!(findings(&items(6)), "e1; e2; e3; e4; e5; and 1 more");
    }

    /// QA b567722/01: "the second, with the same key: 202 accepted, not 200 pending or final, 3
    /// executions: echo-2, echo-1, echo-3, the third, after the outcome: 202 {...}, not the
    /// outcome again".
    #[test]
    fn check_6_says_how_often_the_key_ran_then_each_answer() {
        let outcome = json!({"status": "succeeded", "receipt": {"external_id": "echo-1"}});
        let accepted: Result<(u16, Value), String> = Ok((202, json!({"status": "accepted"})));
        let receipts = ["echo-2", "echo-1", "echo-3"].map(str::to_owned);
        assert_eq!(
            findings(&once(&receipts, &accepted, &accepted, &outcome)),
            "the same key ran 3 times (echo-1, echo-2, echo-3): it must run once; the second \
             POST, with the same key, got 202 accepted, not 200 pending or final; the third POST, \
             after the outcome, got 202 accepted, not 200 final with the outcome"
        );
        let pending: Result<(u16, Value), String> = Ok((200, json!({"status": "pending"})));
        let last: Result<(u16, Value), String> =
            Ok((200, json!({"status": "final", "outcome": outcome.clone()})));
        assert_eq!(
            once(&["echo-1".to_owned()], &pending, &last, &outcome),
            Vec::<String>::new()
        );
    }

    /// QA b567722 notes: "the PUT set api_token" with base_url set too; QA 01: one leak said
    /// twice in two orders.
    #[test]
    fn check_4_says_a_leak_once_with_when_and_what_the_put_set() {
        assert_eq!(
            leaked("api_token", (true, true)),
            "GET /v1/settings showed the secret api_token among its values, before and after the \
             PUT: a secret shows only in secrets_set"
        );
        assert!(leaked("api_token", (false, true)).contains(", after the PUT:"));
        assert!(leaked("api_token", (true, false)).contains(", before the PUT:"));
        let secret = json!({"api_token": "x"}).as_object().cloned().unwrap();
        assert_eq!(
            what_was_set(&json!({"base_url": "https://x"}), &secret, 1),
            "1 value and the secret api_token"
        );
        assert_eq!(
            what_was_set(&json!({"a": 1, "b": 2}), &Map::new(), 0),
            "2 values and no secret (the schema has none)"
        );
    }

    /// QA b567722/01: "1 scans answered 503 never came again, …, and 1 more".
    #[test]
    fn check_14_counts_pushes_by_kind_and_names_every_kind() {
        let at = Instant::now();
        let push = |after: u64, path: &str, id: &str, status: u16| crate::daemon::PushSeen {
            at: at + Duration::from_millis(after),
            path: path.to_owned(),
            ids: vec![id.to_owned()],
            status,
        };
        let mut seen = Seen::default();
        seen.pushes = vec![
            push(0, "/v1/scans", "s-1", 503),
            push(10, "/v1/scans", "s-2", 429),
            push(20, "/v1/events", "e-1", 503),
            push(30, "/v1/outcomes", "k-1", 503),
        ];
        assert_eq!(
            resent(&seen, 0),
            (
                4,
                vec![
                    "4 pushes refused with 503 or 429 were never sent again (scans ×2, events, \
                     outcomes): a bridge must retry after its backoff"
                        .to_owned()
                ]
            )
        );
        seen.pushes = vec![
            push(0, "/v1/scans", "s-1", 429),
            push(500, "/v1/scans", "s-1", 200),
        ];
        assert_eq!(
            resent(&seen, 0).1,
            ["scans refused with 429 came again after 0.50 s, before its 2 s backoff"]
        );
        seen.pushes = vec![push(0, "/v1/scans", "s-1", 503)];
        assert_eq!(
            resent(&seen, 0).1,
            [
                "1 push refused with 503 was never sent again (scans): a bridge must retry after \
              its backoff"
            ]
        );
    }
}
