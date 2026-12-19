//! Read-only precondition checks (`POST /v1/check`, SPEC §9.7, §12.4).

use armageddon_bridge::sdk::{CheckOutcome, Ctx};
use armageddon_proto::check::CheckRequest;
use armageddon_proto::limits::MAX_MESSAGE_CHARS;
use armageddon_proto::{ErrorCode, PreconditionName};
use serde_json::Value;

use crate::alerts;
use crate::bridge::{PRECONDITION_EXISTS, Session};
use crate::client;
use crate::events::{self, LineRef};
use crate::requests;
use crate::settings;

const MAX_RETRY_AFTER_SECS: u64 = 3600;

/// A Splunk ref whose existence can be checked read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExistsTarget<'a> {
    WatchedQuery(&'a str),
    SavedSearch { app: String, name: String },
    Line(LineRef<'a>),
}

impl<'a> ExistsTarget<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        if let Some(name) = events::query_name(text) {
            return settings::is_query_name(name).then_some(Self::WatchedQuery(name));
        }
        if let Some(line) = LineRef::parse(text) {
            return Some(Self::Line(line));
        }
        let rest = text.strip_prefix("splunk:search:")?;
        let (app_key, name_key) = rest.split_once('/')?;
        let app = alerts::decode_key(app_key)?;
        let name = alerts::decode_key(name_key)?;
        Some(Self::SavedSearch { app, name })
    }
}

/// Parses the parameter value for `splunk.exists`: either a bare Splunk ref string or
/// `{"ref": "<splunk ref>", "exists": true|false}` (`exists` defaults to `true`).
pub fn parse_exists_params(value: &Value) -> Result<(&str, bool), String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Ok((text.as_str(), true)),
        Value::Object(map) => {
            let target = map
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    "expected {\"ref\": \"<splunk ref>\", \"exists\": true}".to_owned()
                })?;
            let expected = match map.get("exists") {
                None | Some(Value::Null) => true,
                Some(Value::Bool(expected)) => *expected,
                Some(_) => return Err("exists must be a boolean".to_owned()),
            };
            Ok((target, expected))
        }
        _ => Err("expected {\"ref\": \"<splunk ref>\", \"exists\": true}".to_owned()),
    }
}

/// Evaluates `POST /v1/check` without performing any outside write.
pub async fn evaluate(session: Option<&Session>, req: &CheckRequest, ctx: &Ctx) -> CheckOutcome {
    if req.preconditions.is_empty() {
        return CheckOutcome::ok();
    }
    for name in req.preconditions.as_map().keys() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return CheckOutcome::error(
                ErrorCode::InvalidParams,
                format!("invalid precondition name {name}"),
                None,
            );
        };
        if name != PRECONDITION_EXISTS {
            return CheckOutcome::unsupported(
                precondition,
                format!("Splunk bridge does not evaluate precondition {name}"),
            );
        }
    }
    let Some(session) = session else {
        return CheckOutcome::error(ErrorCode::Unavailable, "the bridge is not configured", None);
    };
    for (name, value) in req.preconditions.as_map() {
        let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
            return CheckOutcome::error(
                ErrorCode::InvalidParams,
                format!("invalid precondition name {name}"),
                None,
            );
        };
        let (target_ref, expected_exists) = match parse_exists_params(value) {
            Ok(parsed) => parsed,
            Err(why) => return CheckOutcome::error(ErrorCode::InvalidParams, why, None),
        };
        let Some(target) = ExistsTarget::parse(target_ref) else {
            return CheckOutcome::error(
                ErrorCode::InvalidParams,
                events::cut(
                    &format!("not a Splunk ref: {target_ref}"),
                    MAX_MESSAGE_CHARS,
                ),
                None,
            );
        };
        let exists = match check_exists(session, &target).await {
            Ok(exists) => exists,
            Err(error) => {
                if matches!(error, client::Error::Unauthorized) {
                    ctx.reconfigure();
                }
                return client_error(&error);
            }
        };
        if exists != expected_exists {
            let found = if exists { "present" } else { "absent" };
            let message = if exists {
                format!("{target_ref} still exists")
            } else {
                format!("{target_ref} does not exist")
            };
            return CheckOutcome::failed(
                precondition,
                found,
                Some(events::cut(&message, MAX_MESSAGE_CHARS).to_owned()),
            );
        }
    }
    CheckOutcome::ok()
}

async fn check_exists(session: &Session, target: &ExistsTarget<'_>) -> Result<bool, client::Error> {
    match target {
        ExistsTarget::WatchedQuery(name) => {
            Ok(session.config.queries.iter().any(|q| q.name == *name))
        }
        ExistsTarget::SavedSearch { app, name } => {
            session.splunk.saved_search_exists(app, name).await
        }
        ExistsTarget::Line(line) => requests::line_exists(session, *line).await,
    }
}

fn client_error(error: &client::Error) -> CheckOutcome {
    let (code, retry_after) = match error {
        client::Error::Unauthorized => (ErrorCode::Unauthorized, None),
        client::Error::RateLimited { retry_after } => (
            ErrorCode::RateLimited,
            retry_after.map(|d| d.as_secs().min(MAX_RETRY_AFTER_SECS)),
        ),
        client::Error::Rejected(_) => (ErrorCode::InvalidParams, None),
        _ => (ErrorCode::UpstreamError, None),
    };
    let message = error.to_string();
    CheckOutcome::error(code, events::cut(&message, MAX_MESSAGE_CHARS), retry_after)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn exists_target_parses_queries_saved_searches_and_lines() {
        assert_eq!(
            ExistsTarget::parse("splunk:search:armageddon/gw-errors"),
            Some(ExistsTarget::WatchedQuery("gw-errors"))
        );
        assert_eq!(
            ExistsTarget::parse("splunk:query:gw-errors"),
            Some(ExistsTarget::WatchedQuery("gw-errors"))
        );
        assert_eq!(
            ExistsTarget::parse("splunk:search:search/custody%20gw%20silence"),
            Some(ExistsTarget::SavedSearch {
                app: "search".to_owned(),
                name: "custody gw silence".to_owned(),
            })
        );
        assert!(matches!(
            ExistsTarget::parse("splunk:event:app~8~4E1F:8:31@1797328500123"),
            Some(ExistsTarget::Line(_))
        ));
        for bad in [
            "jira:issue:PAY-7",
            "splunk:search:armageddon/BAD",
            "splunk:search:search/",
            "splunk:search:/alert",
            "splunk:search:../alert",
            "splunk:search:search/a/b",
            "splunk:search:search/a%2Fb",
            "splunk:event:bad",
        ] {
            assert_eq!(ExistsTarget::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn parse_exists_params_accepts_object_and_ref_string() {
        assert_eq!(
            parse_exists_params(&json!({"ref": "splunk:search:search/a", "exists": true})),
            Ok(("splunk:search:search/a", true))
        );
        assert_eq!(
            parse_exists_params(&json!({"ref": "splunk:search:search/a", "exists": false})),
            Ok(("splunk:search:search/a", false))
        );
        assert_eq!(
            parse_exists_params(&json!({"ref": "splunk:search:search/a"})),
            Ok(("splunk:search:search/a", true))
        );
        assert_eq!(
            parse_exists_params(&json!("splunk:search:search/a")),
            Ok(("splunk:search:search/a", true))
        );
        assert!(parse_exists_params(&json!({})).is_err());
        assert!(parse_exists_params(&json!({"ref": "   "})).is_err());
        assert!(
            parse_exists_params(&json!({"ref": "splunk:search:search/a", "exists": "yes"}))
                .is_err()
        );
        assert!(parse_exists_params(&json!(true)).is_err());
    }
}
