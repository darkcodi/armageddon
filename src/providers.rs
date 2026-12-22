//! Independent HTTPS adapters. Provider endpoints and field mappings informed by the
//! GitLab, Jira, Sentry and Splunk bridge clients. Slack uses Web API directly.
//! No bridge runtime, external project dependencies or executable discovery.
use crate::domain::{Action, Connection, Coverage, Delivery, Scan, Source, Time, now};
use crate::scans::Window;
use chrono::DateTime;
use reqwest::{Method, blocking::RequestBuilder};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;
use url::Url;

mod gitlab;
mod http;
mod jira;
mod sentry;
mod slack;
pub(crate) use slack::slack_changed;
mod splunk;
#[cfg(test)]
mod tests;
use http::{Failure, Http, Reply};

pub fn capabilities(source: Source) -> (Vec<String>, Vec<String>) {
    let tickets = &["ticket.comment", "ticket.transition", "ticket.assign"];
    let (actions, reads): (&[&str], &[&str]) = match source {
        Source::GitLab => (
            &["change.comment", "change.approve"],
            &["object", "thread", "change.diff", "pipeline", "search"],
        ),
        Source::Slack => (
            &["message.reply", "message.send", "message.react"],
            &["thread", "search"],
        ),
        Source::Jira | Source::Sentry => (tickets, &["object", "thread", "search"]),
        Source::Splunk => (&[], &["object", "thread", "search", "x.splunk.query"]),
        Source::Custom => (&[], &[]),
    };
    let owned = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    (owned(actions), owned(reads))
}

pub fn scan(c: &Connection, secret: &str, at: Time, cancel: &AtomicBool) -> Result<Scan, String> {
    let mut api = Api::new(c, secret, Some(cancel))?;
    api.scan(at)
}

pub fn read(
    c: &Connection,
    secret: &str,
    event: &Delivery,
    action: &Action,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut api = Api::new(c, secret, Some(cancel))?;
    api.identify()?;
    api.context(event, action)
}

pub fn execute(
    c: &Connection,
    secret: &str,
    event: &Delivery,
    action: &Action,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut api = Api::new(c, secret, Some(cancel))?;
    api.identify()?;
    api.dispatch(event, action)
}

struct Api<'a> {
    c: &'a Connection,
    secret: &'a str,
    base: String,
    org: String,
    http: Http<'a>,
    user: String,
    workspace: String,
}

impl<'a> Api<'a> {
    fn new(
        c: &'a Connection,
        secret: &'a str,
        cancel: Option<&'a AtomicBool>,
    ) -> Result<Self, String> {
        if secret.trim().is_empty() || secret.chars().any(char::is_control) {
            return Err("Missing or invalid credential".into());
        }
        let url = Url::parse(c.address.trim()).map_err(|_| "Enter the HTTPS server address")?;
        if url.scheme() != "https"
            || url.host().is_none()
            || url.password().is_some()
            || !url.username().is_empty()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Use an HTTPS server without credentials, query or fragment".into());
        }
        let mut org = String::new();
        let address = url.as_str().trim_end_matches('/');
        let base = match c.source {
            Source::GitLab => format!("{address}/api/v4/"),
            Source::Jira => {
                if c.username.trim().is_empty() || c.username.contains(':') {
                    return Err("Enter your Jira email".into());
                }
                format!("{address}/rest/api/3/")
            }
            Source::Sentry => {
                let slug = url.path().trim_matches('/');
                if !simple(slug) {
                    return Err("Use the Sentry host followed by /organization-slug".into());
                }
                org = slug.into();
                format!("{}/api/0/", url.origin().ascii_serialization())
            }
            Source::Splunk => format!("{address}/"),
            Source::Slack => {
                if address != "https://slack.com" {
                    return Err("Use https://slack.com for Slack".into());
                }
                format!("{address}/api/")
            }
            Source::Custom => return Err("Custom bridges use a separate interface".into()),
        };
        Ok(Self {
            c,
            secret,
            base,
            org,
            http: Http::new(cancel)?,
            user: String::new(),
            workspace: String::new(),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let r = self
            .http
            .client
            .request(method, format!("{}{path}", self.base));
        match self.c.source {
            Source::GitLab => r.header("PRIVATE-TOKEN", self.secret),
            Source::Jira => r.basic_auth(self.c.username.trim(), Some(self.secret)),
            _ => r.bearer_auth(self.secret),
        }
    }

    fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Reply, String> {
        let response = self
            .http
            .send(self.request(Method::GET, path).query(params))?;
        self.check(&response.data)?;
        Ok(response)
    }

    fn check(&self, v: &Value) -> Result<(), String> {
        if self.c.source == Source::Slack && v["ok"] != true {
            let reason = match s(v, "error") {
                "missing_scope" => "Token lacks this permission",
                "ratelimited" => "Rate limited",
                "invalid_auth" | "token_revoked" => "Check the token",
                "not_in_channel" | "channel_not_found" => "Check channel access",
                _ => "Request rejected or response incomplete",
            };
            return Err(format!("Slack. {reason}"));
        }
        Ok(())
    }

    // Re-establish the sending identity on every operation. Names can change, IDs
    // cannot. For Slack the team is also part of the account identity.
    fn identify(&mut self) -> Result<String, String> {
        let (path, field) = match self.c.source {
            Source::GitLab => ("user", "id"),
            Source::Jira => ("myself", "accountId"),
            Source::Slack => ("auth.test", "user_id"),
            Source::Splunk => (
                "services/authentication/current-context?output_mode=json",
                "username",
            ),
            Source::Sentry => ("users/me/", "id"),
            Source::Custom => return Err("Unsupported bridge".into()),
        };
        let data = self.get(path, &[])?.data;
        let profile = if self.c.source == Source::Splunk {
            &data["entry"][0]["content"]
        } else {
            &data
        };
        self.user = id(profile, field)?;
        let account = if self.c.source == Source::Slack {
            self.workspace = s(&data, "url").trim_end_matches('/').into();
            format!("{}/{}", id(&data, "team_id")?, self.user)
        } else {
            self.user.clone()
        };
        if !self.c.account.is_empty() && self.c.account != account {
            return Err("The connected account changed. Reconnect to confirm it".into());
        }
        Ok(account)
    }

    fn scan(&mut self, at: Time) -> Result<Scan, String> {
        let mut scan = Scan {
            account: self.identify()?,
            ..Default::default()
        };
        let windows = self.c.scan_windows(at);
        if windows.is_empty() {
            return Err("Configure at least one watch".into());
        }
        for (scope, window) in windows {
            // A previous watch must not consume this one's result budget.
            // Defer a watch that won't fit, without recording a false partial.
            let mut out = vec![];
            let result = match self.c.source {
                Source::GitLab => self.gitlab_scan(scope, window, &mut out),
                Source::Slack => self.slack_scan(scope, window, &mut out),
                Source::Jira => self.jira_scan(scope, window, &mut out),
                Source::Sentry => self.sentry_scan(scope, window, &mut out),
                Source::Splunk => self.splunk_scan(scope, window, &mut out),
                Source::Custom => return Err("Unsupported bridge".into()),
            };
            if scan.deliveries.len() + out.len() > 1000 {
                break;
            }
            for delivery in &mut out {
                delivery.scope = scope.into();
                if !Url::parse(&delivery.url).is_ok_and(|u| {
                    u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
                }) {
                    delivery.url.clear();
                }
            }
            let error = result.err();
            scan.coverage.push(Coverage {
                scope: scope.into(),
                at,
                window: Some(window),
                count: out.len(),
                partial: match error.as_deref() {
                    Some(PARTIAL | http::TOO_LARGE) => true,
                    Some(http::TIMEOUT | http::DEADLINE) => !out.is_empty(),
                    _ => false,
                },
                error,
            });
            scan.deliveries.extend(out);
            if scan.deliveries.len() == 1000 || self.http.expired() {
                break;
            }
        }
        // A delivery can appear in several scopes. Keep the urgent flag if any match.
        scan.deliveries.sort_by_key(|d| !d.urgent);
        let mut seen = std::collections::HashSet::new();
        scan.deliveries.retain(|d| seen.insert(d.key.clone()));
        scan.deliveries.sort_by_key(|d| d.at);
        Ok(scan)
    }

    fn context(&self, e: &Delivery, a: &Action) -> Result<String, String> {
        if !capabilities(self.c.source).1.contains(&a.kind) {
            return Err("Unsupported read".into());
        }
        let mut data = match self.c.source {
            Source::GitLab => self.gitlab_read(e, a)?,
            Source::Slack => self.slack_read(e, a)?,
            Source::Jira => self.jira_read(e, a)?,
            Source::Sentry => self.sentry_read(e, a)?,
            Source::Splunk => self.splunk_read(e, a)?,
            Source::Custom => return Err("Unsupported bridge".into()),
        };
        prune(&mut data);
        Ok(limit(
            &data.to_string().replace(self.secret, "[redacted]"),
            16000,
        ))
    }

    fn dispatch(&self, e: &Delivery, a: &Action) -> Result<String, String> {
        if !capabilities(self.c.source).0.contains(&a.kind) {
            return Err("Unsupported action".into());
        }
        if a.body.trim().is_empty() && a.kind != "change.approve" {
            return Err("Action content is empty".into());
        }
        // All validation and freshness reads finish before the single send.
        let (method, path, body) = match self.c.source {
            Source::GitLab => self.gitlab_action(e, a)?,
            Source::Slack => self.slack_action(e, a)?,
            Source::Jira => self.jira_action(e, a)?,
            Source::Sentry => self.sentry_action(e, a)?,
            _ => return Err("Read-only bridge".into()),
        };
        let response = self
            .http
            .send(self.request(method, &path).json(&body))
            .map_err(|err| match err {
                Failure::Refused(s) => s,
                Failure::Unconfirmed(s) => format!("Unknown: {s}"),
            })?
            .data;
        if self.c.source == Source::Slack && response["ok"] == false {
            self.check(&response)?;
        }
        let receipt = match a.kind.as_str() {
            "message.send" | "message.reply" if response["ok"] == true => id(&response, "ts"),
            "message.react" if response["ok"] == true => Ok("Reaction added".into()),
            "change.comment" | "ticket.comment" => id(&response, "id"),
            "change.approve"
                if response["approved_by"].is_array() || response["approved"].is_boolean() =>
            {
                Ok("Approval recorded".into())
            }
            "ticket.transition" | "ticket.assign"
                if response.is_null() || response["id"] != Value::Null =>
            {
                Ok("Issue updated".into())
            }
            _ => Err("No receipt".into()),
        }
        .map_err(|_| "Unknown: Provider did not confirm the action")?;
        Ok(format!("{} confirmed · {receipt}", self.c.source.name()))
    }
}

type Write = Result<(Method, String, Value), String>;
const PARTIAL: &str = "Partial scan. Provider result limit reached";
const INVALID: &str = "Invalid or incomplete provider response";

fn emit(out: &mut Vec<Delivery>, mut event: Delivery) -> Result<(), String> {
    if out.len() >= 1000 {
        return Err(PARTIAL.into());
    }
    if event.key.len() > 8192 || event.url.len() > 8192 || event.target.to_string().len() > 8192 {
        return Err("Provider event exceeds the size limit".into());
    }
    event.title = limit(&event.title, 240);
    event.body = limit(&event.body, 8000);
    out.push(event);
    Ok(())
}

// Provider JSON often embeds profiles, private download links and debugger
// locals next to the requested thread, diff or trace.
fn prune(data: &mut Value) {
    match data {
        Value::Object(map) => {
            map.retain(|key, _| {
                !matches!(
                    key.to_ascii_lowercase().as_str(),
                    "vars"
                        | "cookies"
                        | "headers"
                        | "authorization"
                        | "password"
                        | "token"
                        | "secret"
                        | "email"
                        | "emailaddress"
                        | "avatarurls"
                        | "avatar_url"
                        | "url_private"
                        | "url_private_download"
                        | "user_profile"
                )
            });
            map.values_mut().for_each(prune);
        }
        Value::Array(items) => items.iter_mut().for_each(prune),
        _ => {}
    }
}

// Only preflight checks can produce this outcome. A failed write with
// an uncertain receipt must keep its unconfirmed status.
pub const OUTDATED: &str = "Outdated · ";
pub fn outdated(why: &str) -> String {
    format!("{OUTDATED}{why}")
}

fn fresh(e: &Delivery, state: Value) -> Result<(), String> {
    if state.is_null() || e.target["state"] != state {
        return Err(outdated(
            "Remote target changed. Scan again and review a new proposal",
        ));
    }
    Ok(())
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
fn simple(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 192
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn id(v: &Value, key: &str) -> Result<String, String> {
    match &v[key] {
        Value::String(st)
            if !st.trim().is_empty() && st.len() <= 256 && !st.chars().any(char::is_control) =>
        {
            Ok(st.clone())
        }
        n if n.is_u64() => Ok(n.to_string()),
        _ => Err(INVALID.into()),
    }
}
fn num(v: &Value, key: &str) -> Result<String, String> {
    let n = id(v, key)?;
    if n.bytes().all(|c| c.is_ascii_digit()) {
        Ok(n)
    } else {
        Err(INVALID.into())
    }
}
fn rows(v: &Value) -> Result<&[Value], String> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| INVALID.into())
}
fn timestamp(time: &str) -> Result<Time, String> {
    DateTime::parse_from_rfc3339(time)
        .or_else(|_| DateTime::parse_from_str(time, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .map(|d| d.timestamp())
        .map_err(|_| INVALID.into())
}
fn iso(t: Time) -> Result<String, String> {
    DateTime::from_timestamp(t, 0)
        .map(|t| t.to_rfc3339())
        .ok_or_else(|| "Invalid scan start".into())
}
fn limit(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}… [truncated]", text.split_at(i).0),
        None => text.to_owned(),
    }
}
