//! The Pins page (G P) against the fake daemon: its `pins` snapshot, the frame's six pins.
//! `--blocks` pins each block of `objects/pin-blocks.json` on its own; `--empty` has no pins;
//! `--unserved` refuses the topic as today's daemon does; `--refuse` refuses every press as
//! invalid, in the daemon's words for a pin that takes none.
#![allow(clippy::unwrap_used)]
use armageddon::{
    api::{
        fake::FakeDaemon,
        store::{Config, Store, StoreHandle},
    },
    assets, chrome,
    clock::Clock,
    keys, motion,
    shell::Shell,
    theme,
};
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Response};
use gpui::AppContext as _;
use gpui_component::Root;
use serde_json::{Value, json};

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api");
    let arg = std::env::args().nth(1);
    let pins: Option<Value> = match arg.as_deref() {
        Some("--unserved") => None,
        Some("--empty") => Some(json!([])),
        Some("--blocks") => {
            let blocks: Vec<Value> = serde_json::from_slice(
                &std::fs::read(fixtures.join("objects/pin-blocks.json")).unwrap(),
            )
            .unwrap();
            // As frame pins-blocks groups them: its label, its blocks, whether wide.
            let sheet: [(&str, &[usize], bool); 15] = [
                ("Stat", &[0], false),
                ("Progress", &[1], false),
                ("Status pills", &[2], false),
                ("Table", &[3], true),
                ("List", &[4], false),
                ("Chart · line", &[5], true),
                ("Facts", &[6], false),
                ("Chart · bar", &[7], false),
                ("Chart · area", &[8], false),
                ("Text", &[9], false),
                ("Section", &[10, 11], false),
                ("Button and text field", &[12, 13], false),
                ("Choice", &[14], false),
                ("Choice · after", &[15], false),
                ("Checklist", &[16], false),
            ];
            let mut pins: Vec<Value> = sheet
                .iter()
                .enumerate()
                .map(|(n, (title, at, wide))| {
                    let blocks: Vec<Value> = at.iter().map(|i| blocks[*i].clone()).collect();
                    let waits = blocks.iter().any(|b| {
                        b["block"] == "choice" && b["chosen"].is_null()
                            || b["block"] == "buttons"
                                && b["awaits"] == true
                                && b["pressed"].is_null()
                    });
                    json!({
                        "id": format!("pin_01JFQ00000000000000BLOCK{n:02}"),
                        "kind": "agent",
                        "title": title,
                        "by": {"by": "agent", "role": "investigator",
                               "session": "ses_01JFN0000000000INVESTIGAT1"},
                        "wide": wide,
                        "version": 1,
                        "updated_at": "2026-12-15T11:23:00Z",
                        "waits_on_you": waits,
                        "blocks": blocks,
                    })
                })
                .collect();
            pins.push(json!({
                "id": "pin_01JFQ00000000000000BLOCK15",
                "kind": "agent",
                "title": "Image with a caption",
                "by": {"by": "agent", "role": "investigator",
                       "session": "ses_01JFN0000000000INVESTIGAT1"},
                "version": 1,
                "updated_at": "2026-12-15T11:23:00Z",
                "waits_on_you": false,
                "blocks": [blocks[17].clone()],
            }));
            Some(Value::Array(pins))
        }
        Some("--resting") => {
            let mut golden: Value =
                serde_json::from_slice(&std::fs::read(fixtures.join("objects/pins.json")).unwrap())
                    .unwrap();
            for pin in golden.as_array_mut().unwrap() {
                if pin["by"]["by"] == "agent" {
                    pin["resting"] = json!(true);
                    pin["waits_on_you"] = json!(false);
                }
            }
            Some(golden)
        }
        _ => {
            let golden: Value =
                serde_json::from_slice(&std::fs::read(fixtures.join("objects/pins.json")).unwrap())
                    .unwrap();
            Some(golden)
        }
    };
    if arg.as_deref() == Some("--refuse") {
        fake.answer_with(
            "pins.press",
            Response::error(
                0,
                ApiError::new(ApiErrorCode::InvalidParams, "This pin takes no answers."),
            ),
        );
    }
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "pins" {
            return None;
        }
        Some((
            match &pins {
                Some(pins) => Response::ok(
                    r.id,
                    &json!({"topic": "pins", "seq": 12, "snapshot": {"pins": pins}}),
                )
                .unwrap(),
                None => Response::error(
                    r.id,
                    ApiError::new(ApiErrorCode::Unavailable, "pins aren't served yet"),
                ),
            },
            vec![],
        ))
    });
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_secs(1)],
        start_patience: std::time::Duration::from_secs(10),
        binary: None,
        starter: std::sync::Arc::new(|| Err(std::io::Error::other("fixture"))),
    };
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            motion::follow(cx);
            let at = "2026-12-15T11:24:00Z";
            cx.set_global(Clock::Fixed(at.parse().unwrap()));
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store));
            armageddon::app::install_live(cx);
            let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
            cx.open_window(options, |window, cx| {
                let shell = cx.new(|cx| Shell::new(Default::default(), cx));
                window.focus(&shell.read(cx).first_focus(cx), cx);
                shell.update(cx, |s, cx| s.watch_focus(window, cx));
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
