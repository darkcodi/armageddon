//! Settings › Bridges (frames `bridges`, `bridges-empty`, `bridge-overview`, `bridge-coverage`,
//! and the bridge dialogs): the list, a bridge's page, its coverage, and every word they say
//! (DESIGN, Bridge states).

pub mod add;
pub mod form;
pub mod timeline;
pub mod token;
pub mod words;

/// A bridge for tests, as the daemon would send it, whose health the shell reads as `health`.
#[cfg(test)]
pub fn sample(
    name: &str,
    health: crate::model::BridgeHealth,
) -> armageddon_proto::local_api::Bridge {
    use crate::model::BridgeHealth;
    let since = "2026-12-15T08:00:00Z";
    let status = match health {
        BridgeHealth::Ok => serde_json::json!({"state": "ok", "since": since}),
        BridgeHealth::Behind => serde_json::json!({"state": "degraded", "since": since}),
        BridgeHealth::NeedsSettings => {
            serde_json::json!({"state": "needs_settings", "since": since})
        }
        BridgeHealth::Failed => serde_json::json!({"state": "error", "since": since}),
    };
    let id: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": id,
        "name": name,
        "mode": {"mode": "command", "program": format!("{id}-bridge")},
        "enabled": true,
        "registered_at": "2026-12-01T09:00:00Z",
        "status": status,
        "coverage": {"fresh": 0, "stale": 0, "broken": 0, "archived": 0},
    }))
    .unwrap()
}
