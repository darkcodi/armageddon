use serde_json::Value;

use crate::error::Problem;
use crate::vocab::{ActionKind, StandardActionKind};

/// A standard proposal may contain only fields understood by this version of the app.
/// Check the original JSON, including keys whose value is null. A round trip through the
/// wire types would discard unknown fields, explicit defaults and nulls alike.
///
/// This is local to proposals. [`crate::StandardPayload::parse`] still checks the values
/// and required fields and ignores extensions on the bridge wire (SPEC §§3, 5). A vendor
/// payload has a full JSON preview and its own schema.
pub fn check_preview_fields(kind: &ActionKind, payload: &Value) -> Result<(), Problem> {
    let Some(kind) = kind.standard() else {
        return Ok(());
    };
    check_object("payload", payload, fields(kind))
}

fn fields(kind: StandardActionKind) -> &'static [&'static str] {
    use StandardActionKind::*;
    match kind {
        MessageReply => &["in", "text", "text_format", "broadcast"],
        MessageSend => &["to", "text", "text_format"],
        MessageReact => &["on", "emoji"],
        TicketComment => &["ticket", "text", "text_format"],
        TicketTransition => &["ticket", "to_status", "comment"],
        TicketAssign => &["ticket", "assignee"],
        ChangeComment => &["change", "text", "in_reply_to", "position"],
        ChangeApprove => &["change"],
        ChangeOpen => &[
            "project",
            "source_branch",
            "target_branch",
            "title",
            "description",
            "draft",
        ],
        TestEcho => &["text"],
    }
}

const POSITION: &[&str] = &["path", "line", "side"];

fn check_object(path: &str, value: &Value, allowed: &[&str]) -> Result<(), Problem> {
    let Some(object) = value.as_object() else {
        return Err(Problem::new(path, "expected an object"));
    };
    for (key, value) in object {
        if !allowed.contains(&key.as_str()) {
            // Only quote a short, unambiguous field name. A key is arbitrary input and
            // could itself contain a secret, a line break or another path.
            let safe = key.len() <= 32
                && key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !key.contains("armb_");
            let at = if safe {
                format!("{path}.{key}")
            } else {
                path.to_owned()
            };
            return Err(Problem::new(at, "unknown field in a standard action"));
        }
        // Serde can also read structs from arrays and enum variants from objects.
        // Only change.comment.position admits a nested object in a standard preview.
        if key == "position" && !value.is_null() {
            check_object("payload.position", value, POSITION)?;
        } else if value.is_array() || value.is_object() {
            return Err(Problem::new(
                format!("{path}.{key}"),
                "expected a scalar value",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preview_fields_match_the_standard_schemas_exactly() {
        let files = crate::schemas::files();
        let check = |schema: &Value, allowed: &[&str]| {
            let properties = schema["properties"].as_object().unwrap();
            assert_eq!(properties.len(), allowed.len());
            for key in properties.keys() {
                assert!(allowed.contains(&key.as_str()), "{key}");
            }
        };
        for &kind in StandardActionKind::ALL {
            let path = format!("action-payload/{kind}.json");
            let schema = &files.iter().find(|f| f.path == path).unwrap().schema;
            check(schema, fields(kind));
            if kind == StandardActionKind::ChangeComment {
                check(&schema["$defs"]["Position"], POSITION);
            }
        }
    }

    #[test]
    fn preview_fields_require_objects_and_only_scalars_inside_position() {
        let kind = "change.comment".try_into().unwrap();
        for (payload, path) in [
            (json!(["ref", "text", null, null]), "payload"),
            (json!({"position": ["x", 3, "new"]}), "payload.position"),
            (
                json!({"position": {"side": {"new": null}}}),
                "payload.position.side",
            ),
            (json!({"text": [{"hidden": 1}]}), "payload.text"),
        ] {
            assert_eq!(
                check_preview_fields(&kind, &payload).unwrap_err().path,
                path
            );
        }
        assert_eq!(
            check_preview_fields(&kind, &json!({"position": null})),
            Ok(())
        );
    }

    #[test]
    fn preview_fields_never_reflect_values_or_unsafe_names() {
        let kind = "change.comment".try_into().unwrap();
        for key in [
            "",
            "a.b",
            "a[0]",
            "x\nline",
            "armb_secret",
            "x\u{202e}",
            &"x".repeat(33),
        ] {
            let payload = json!({"position": {key: "private-value"}});
            let problem = check_preview_fields(&kind, &payload).unwrap_err();
            assert_eq!(problem.path, "payload.position");
            assert!(!problem.message.contains("private-value"));
            assert!(problem.message.len() < 100);
        }
        let key = "x".repeat(32);
        let problem =
            check_preview_fields(&kind, &json!({(key.clone()): "private-value"})).unwrap_err();
        assert_eq!(problem.path, format!("payload.{key}"));
        assert!(!problem.message.contains("private-value"));
    }
}
