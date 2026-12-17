//! Inbox filters and triage on an isolated socket with the app fixtures.
//! --incident-post, --incident-percent or --incident-midnight shows a checked
//! search. Add --mismatch and press F8 to change the revision under review.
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

#[path = "../src/inbox/group_fixtures.rs"]
mod group_fixtures;
#[path = "../src/inbox/incident_fixture.rs"]
mod incident_fixture;
fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    use armageddon_proto::local_api::proposals::ProposalState as State;
    use serde_json::json;
    let load = |name: &str| {
        armageddon::fixture::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/app")
                .join(name),
        )
        .unwrap()
        .api
        .proposals
    };
    let states = load("card-states.json");
    let mut all = load("cards.json");
    use incident_fixture::Case;
    let incident = std::env::args().find_map(|arg| match arg.as_str() {
        "--incident-post" => Some(Case::Latency),
        "--incident-percent" => Some(Case::Percent),
        "--incident-midnight" => Some(Case::Midnight),
        _ => None,
    });
    if let Some(case) = incident {
        case.prepare(&mut all[1]);
        incident_fixture::serve(&fake, &all[1]);
    }
    all.extend(states.clone());
    // --mismatch: F8 pushes revision 2 for PAY-42. The first read
    // is ahead of it and a deliberate reselect gets the right version.
    let mismatch = std::env::args().any(|a| a == "--mismatch").then(|| {
        let mut p = if incident.is_some() {
            json!(all[1])
        } else {
            json!(
                all.iter()
                    .find(|p| p.brief.id.as_str() == "prop_01JFP000000000000000000002")
                    .unwrap()
            )
        };
        p["brief"]["what"]["revision"] = json!(2);
        p
    });
    fake.handle("proposals.get", move |r| {
        let p = all.iter().find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    fake.handle("proposals.list", move |r| {
        let filter = r.params["filter"].as_str()?;
        let rows = states
            .iter()
            .map(|p| &p.brief)
            .filter(|b| {
                matches!(
                    (filter, &b.state),
                    ("hidden", State::Hidden { .. })
                        | ("deferred", State::Deferred { .. })
                        | (
                            "decided",
                            State::Sent { .. } | State::Rejected { .. } | State::Dismissed { .. }
                        )
                )
            })
            .collect::<Vec<_>>();
        Some((Response::ok(r.id, &json!({"rows":rows})).ok()?, vec![]))
    });
    if std::env::args().any(|a| a == "--many") {
        let mut many = group_fixtures::Many::new(load("cards.json"));
        if std::env::args().any(|a| a == "--inline") {
            many.inline();
        }
        if std::env::args().any(|a| a == "--broadcast") {
            many.broadcast();
        }
        if std::env::args().any(|a| a == "--focus") {
            use armageddon_proto::local_api::wire::encode_line;
            let summary = many.mixed_focus();
            let auth = many.auth.clone();
            many.serve(&fake);
            // Start Focus after the last read in the first group review.
            let reads = std::sync::atomic::AtomicUsize::new(0);
            fake.handle("autonomy.get", move |r| {
                let mut pushes = vec![];
                if reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
                    let push = json!({"topic":"inbox","seq":5121,
                        "data":{"change":"summary","summary":summary}});
                    pushes.push(encode_line(&push).ok()?);
                }
                Some((Response::ok(r.id, &auth).ok()?, pushes))
            });
        } else {
            many.serve(&fake);
        }
        if std::env::args().any(|a| a == "--unavailable") {
            fake.answer_with(
                "autonomy.get",
                Response::error(
                    0,
                    ApiError::new(ApiErrorCode::Unavailable, "diagnostic-canary"),
                ),
            );
        }
        if std::env::args().any(|a| a == "--uncertain") {
            fake.answer_with(
                "proposals.approve_workstream",
                Response::error(
                    0,
                    ApiError::new(ApiErrorCode::Internal, "diagnostic-canary"),
                ),
            );
        }
        if std::env::args().any(|a| a == "--conflict") {
            let mut conflict: serde_json::Value = serde_json::from_str(include_str!(
                "../../../fixtures/local_api/errors/conflict.group.json"
            ))
            .unwrap();
            fake.answer_with(
                "proposals.approve_workstream",
                serde_json::from_value(conflict["response"].take()).unwrap(),
            );
        }
    }
    if std::env::args().any(|a| a == "--refuse-feedback") {
        fake.answer_with(
            "proposals.feedback",
            Response::error(
                0,
                ApiError::new(ApiErrorCode::Forbidden, "diagnostic-canary"),
            ),
        );
    }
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
            // Keep the private daemon alive after the launch callback, including
            // when this run does not need the optional F8 mismatch.
            let mut once = mismatch;
            cx.observe_keystrokes(move |key, _, _| {
                if key.keystroke.key == "f8"
                    && let Some(p) = once.take()
                {
                    push_mismatch(&fake, p);
                }
            })
            .detach();
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            motion::follow(cx);
            let at = incident.map_or("2026-12-15T11:24:00Z", Case::now);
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

fn push_mismatch(fake: &FakeDaemon, p: serde_json::Value) {
    use armageddon_proto::local_api::wire::encode_line;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let push = serde_json::json!({"topic":"inbox","seq":5121,
        "data":{"change":"row","row":p["brief"]}});
    let reads = AtomicUsize::new(0);
    fake.handle("proposals.get", move |r| {
        if r.params["id"] != p["brief"]["id"] {
            return None;
        }
        let mut reply = p.clone();
        match reads.fetch_add(1, Ordering::Relaxed) {
            0 => reply["brief"]["what"]["revision"] = serde_json::json!(3),
            1 => {}
            _ => return None,
        }
        Some((Response::ok(r.id, &reply).ok()?, vec![]))
    });
    fake.send(&encode_line(&push).unwrap()).unwrap();
}
