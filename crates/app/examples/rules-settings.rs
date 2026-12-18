//! Settings → Rules and memory (frame `settings-rules`) on an isolated fake socket that keeps
//! the rules and memories as the daemon would: each write makes a version, a write on another
//! version is `conflict`, remove answers the item removed, and undo restores the version before.
//!
//! `--unserved` answers `rules.list` with `unknown_method`, as a daemon that doesn't serve the
//! page yet. `--older` answers a never or ask add as a daemon from before those parts, so the
//! refusal can be seen.
#![allow(clippy::unwrap_used)]

use armageddon::{
    api::{
        fake::FakeDaemon,
        store::{Config, Store, StoreHandle},
    },
    assets, chrome, keys, motion,
    settings_window::{self, Page, SettingsWindow},
    theme,
};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode,
    wire::{Request, Response},
};
use gpui::{AppContext as _, Focusable as _};
use gpui_component::Root;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW: &str = "2026-12-15T11:24:00Z";

/// Every item, by its list, with each version it had: the last is current.
#[derive(Default)]
struct Book {
    rules: Vec<Vec<(Value, Value)>>,
    memories: Vec<Vec<(Value, Value)>>,
}

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/local_api/methods/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["response"]["result"].clone()
}

fn error(r: &Request, code: ApiErrorCode, message: &str) -> Option<(Response, Vec<Vec<u8>>)> {
    Some((Response::error(r.id, ApiError::new(code, message)), vec![]))
}

impl Book {
    fn load() -> Self {
        let list = fixture("rules.list");
        let history = fixture("rules.history");
        let mut book = Book::default();
        for rule in list["rules"].as_array().unwrap() {
            let versions = if rule["id"] == "rule_01JFR000000000000000SHORT3" {
                history["versions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .map(|v| {
                        let mut r = rule.clone();
                        r["name"] = v["name"].clone();
                        r["version"] = v["version"].clone();
                        (r, v["change"].clone())
                    })
                    .collect()
            } else {
                vec![(rule.clone(), json!({"change":"added"}))]
            };
            book.rules.push(versions);
        }
        for memory in list["memories"].as_array().unwrap() {
            book.memories
                .push(vec![(memory.clone(), json!({"change":"added"}))]);
        }
        book
    }

    fn list(&self) -> Value {
        let shown = |items: &Vec<Vec<(Value, Value)>>| -> Vec<Value> {
            items
                .iter()
                .map(|v| v.last().unwrap().0.clone())
                .filter(|i| i.get("removed") != Some(&json!(true)))
                .collect()
        };
        json!({"rules": shown(&self.rules), "memories": shown(&self.memories)})
    }

    fn items(&mut self, memory: bool) -> &mut Vec<Vec<(Value, Value)>> {
        if memory {
            &mut self.memories
        } else {
            &mut self.rules
        }
    }

    /// A write on `id` at `version`: `change` makes the next version from the current one.
    fn write(
        &mut self,
        r: &Request,
        memory: bool,
        change: impl FnOnce(&mut Value, &[(Value, Value)]) -> Value,
    ) -> Option<(Response, Vec<Vec<u8>>)> {
        let id = r.params["id"].clone();
        let Some(versions) = self
            .items(memory)
            .iter_mut()
            .find(|v| v.last().unwrap().0["id"] == id)
        else {
            return error(r, ApiErrorCode::NotFound, "no such item");
        };
        let current = versions.last().unwrap().0.clone();
        if current["version"] != r.params["version"] {
            return error(r, ApiErrorCode::Conflict, "another version");
        }
        let mut next = current.clone();
        let what = change(&mut next, versions);
        next["version"] = json!(current["version"].as_u64().unwrap() + 1);
        next["updated_at"] = json!(NOW);
        versions.push((next.clone(), what));
        Some((Response::ok(r.id, &next).ok()?, vec![]))
    }
}

fn main() {
    let unserved = std::env::args().any(|a| a == "--unserved");
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let book = Arc::new(Mutex::new(Book::load()));
    let b = book.clone();
    fake.handle("rules.list", move |r| {
        if unserved {
            return error(r, ApiErrorCode::UnknownMethod, "rules.list");
        }
        Some((Response::ok(r.id, &b.lock().unwrap().list()).ok()?, vec![]))
    });
    let b = book.clone();
    fake.handle("rules.set_enabled", move |r| {
        let enabled = r.params["enabled"].clone();
        b.lock().unwrap().write(r, false, |next, _| {
            next["enabled"] = enabled.clone();
            json!({"change": if enabled == json!(true) {"enabled"} else {"disabled"}})
        })
    });
    let b = book.clone();
    fake.handle("rules.edit", move |r| {
        let name = r.params["name"].clone();
        b.lock().unwrap().write(r, false, |next, _| {
            next["name"] = name;
            json!({"change":"edited"})
        })
    });
    for (method, memory) in [("rules.remove", false), ("memories.remove", true)] {
        let b = book.clone();
        fake.handle(method, move |r| {
            b.lock().unwrap().write(r, memory, |next, _| {
                next["removed"] = json!(true);
                json!({"change":"removed"})
            })
        });
    }
    for (method, memory) in [("rules.undo", false), ("memories.undo", true)] {
        let b = book.clone();
        fake.handle(method, move |r| {
            b.lock().unwrap().write(r, memory, |next, versions| {
                let n = versions.len();
                if n < 2 {
                    return json!({"change":"edited"});
                }
                let (before, _) = &versions[n - 2];
                let version = next["version"].clone();
                *next = before.clone();
                next["version"] = version;
                json!({"change":"undone","to":before["version"]})
            })
        });
    }
    let b = book.clone();
    fake.handle("memories.edit", move |r| {
        let text = r.params["text"].clone();
        b.lock().unwrap().write(r, true, |next, _| {
            next["text"] = text;
            json!({"change":"edited"})
        })
    });
    let older = std::env::args().any(|a| a == "--older");
    let b = book.clone();
    fake.handle("rules.add", move |r| {
        if older && r.params["does"]["does"] != "guide" {
            let mut e = ApiError::new(ApiErrorCode::InvalidParams, "an old daemon");
            e.details.path = Some("does".into());
            return Some((Response::error(r.id, e), vec![]));
        }
        let mut book = b.lock().unwrap();
        let n = book.rules.len();
        let rule = json!({
            "id": format!("rule_01JFR{n:0>18}NEW"),
            "name": r.params["name"],
            "does": r.params["does"],
            "origin": {"origin":"you_said","at":NOW},
            "enabled": true,
            "applied": 0,
            "version": 1,
            "updated_at": NOW,
        });
        book.rules
            .push(vec![(rule.clone(), json!({"change":"added"}))]);
        Some((Response::ok(r.id, &rule).ok()?, vec![]))
    });
    let b = book.clone();
    fake.handle("rules.history", move |r| {
        let book = b.lock().unwrap();
        let versions = book
            .rules
            .iter()
            .find(|v| v.last().unwrap().0["id"] == r.params["id"])?;
        let lines: Vec<Value> = versions
            .iter()
            .rev()
            .map(|(rule, change)| {
                json!({
                    "version": rule["version"], "name": rule["name"], "does": rule["does"],
                    "enabled": rule["enabled"], "removed": rule.get("removed") == Some(&json!(true)),
                    "change": change, "at": rule["updated_at"],
                })
            })
            .collect();
        Some((Response::ok(r.id, &json!({"versions": lines})).ok()?, vec![]))
    });
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_secs(1)],
        start_patience: std::time::Duration::from_secs(10),
        binary: None,
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
    };
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            settings_window::actions(cx);
            motion::follow(cx);
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store));
            let options = chrome::options("Settings", 1440., 900., (720., 600.), cx);
            cx.open_window(options, |window, cx| {
                let settings = cx.new(|cx| SettingsWindow::new(Page::Rules, window, cx));
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
