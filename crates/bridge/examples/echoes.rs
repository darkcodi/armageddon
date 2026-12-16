//! A bridge as its author writes it with the SDK: a room to watch, set from the app, with a
//! token kept as a secret. `M1-mock` grows it into the mock bridge.
//!
//! Run by the daemon (SPEC §7.2), or by hand with the five `ARMAGEDDON_*` variables set.

use armageddon_bridge::sdk::{self, Bridge, Configured, Ctx, Describe, Settings};
use armageddon_proto::error::Problem;
use armageddon_proto::hello::Scope;
use serde_json::json;

struct Echoes;

impl Bridge for Echoes {
    fn describe(&self) -> Describe {
        Describe::new("Echoes", env!("CARGO_PKG_VERSION"), "echo")
            .settings_schema(json!({
                "type": "object",
                "required": ["room", "api_token"],
                "properties": {
                    "api_token": {"type": "string", "format": "secret", "title": "Token"},
                    "room": {"type": "string", "title": "Room", "examples": ["ops"]},
                    "interval_minutes": {"type": "integer", "minimum": 1, "default": 5}
                }
            }))
            .event_kinds(["message.channel"])
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        match settings.value::<String>("room") {
            Some(room) if !room.trim().is_empty() => Vec::new(),
            _ => vec![Problem::new("room", "Set a room")],
        }
    }

    async fn configure(&self, settings: &Settings, _ctx: &Ctx) -> Configured {
        let (Some(room), Some(_token)) = (
            settings.value::<String>("room"),
            settings.secret("api_token"),
        ) else {
            return Configured::needs_settings("Set a room and a token");
        };
        let minutes: u32 = settings.value("interval_minutes").unwrap_or(5);
        let Ok(id) = format!("room:{room}").parse() else {
            return Configured::error(format!("{room} can't be a scope"));
        };
        Configured::ok().scope(Scope {
            id,
            label: format!("#{room}"),
            kind: "room".to_owned(),
            interval_seconds: Some(minutes * 60),
        })
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    sdk::run(Echoes).await
}
