//! Serde and schema helpers shared by the wire types.
//!
//! SPEC §3: an optional field may be omitted or `null`, and the two mean the same. `Option<T>`
//! fields get that from serde. Lists, maps and flags that default to empty or `false` use
//! [`or_default`] to read `null` as the default, and [`allow_null`] so that their schema says so.

use schemars::Schema;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

/// Reads `null` as `T::default()`. With `#[serde(default)]`, an omitted field reads the same.
pub(crate) fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// For `skip_serializing_if`: leaves out a field that holds its default.
pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// A schema transform: the field may also be `null`.
pub(crate) fn allow_null(schema: &mut Schema) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    match object.get_mut("type") {
        Some(Value::String(single)) => {
            let single = std::mem::take(single);
            object.insert("type".to_owned(), json!([single, "null"]));
        }
        Some(Value::Array(types)) => {
            if !types.iter().any(|t| t == "null") {
                types.push(json!("null"));
            }
        }
        _ => {
            let inner = std::mem::take(object);
            object.insert(
                "anyOf".to_owned(),
                json!([Value::Object(inner), {"type": "null"}]),
            );
        }
    }
}

/// A schema from a JSON object. Anything else gives the schema that allows everything.
pub(crate) fn schema(value: Value) -> Schema {
    match value {
        Value::Object(object) => Schema::from(object),
        _ => Schema::from(Map::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_null_widens_a_type_or_wraps_a_reference() {
        let mut typed = schema(json!({"type": "array"}));
        allow_null(&mut typed);
        assert_eq!(typed, json!({"type": ["array", "null"]}));

        let mut already = schema(json!({"type": ["string", "null"]}));
        allow_null(&mut already);
        assert_eq!(already, json!({"type": ["string", "null"]}));

        let mut reference = schema(json!({"$ref": "#/$defs/Fields"}));
        allow_null(&mut reference);
        assert_eq!(
            reference,
            json!({"anyOf": [{"$ref": "#/$defs/Fields"}, {"type": "null"}]})
        );
    }
}
