use super::*;
use crate::api::fake::FakeDaemon;
use crate::settings_window::tests::{click, live, rooted_live, until};
use armageddon_proto::local_api::{ApiError, Response};
use gpui::{TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};
const READ: &str = "agents.review_projects";
const APPLY: &str = "agents.apply_review_project";
const PROJECT: &str = "gitlab:project:pay/api";
const DIRECTORY: &str = "/Projects/Team Pay/api.git";

fn connected() -> Value {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/agents.apply_review_project.json"
    ))
    .unwrap();
    fixture["response"]["result"].take()
}
fn declare(d: &FakeDaemon, edit: impl FnOnce(&mut Value)) {
    let mut f: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap();
    let mut list = f["response"]["result"].take();
    edit(
        list["bridges"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["id"] == "gitlab")
            .unwrap(),
    );
    d.answer_with("bridges.list", Response::ok(0, &list).unwrap());
    d.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"bridges","seq":412,"snapshot":list["bridges"]}),
            )
            .ok()?,
            vec![],
        ))
    });
}
struct Open {
    _dir: tempfile::TempDir,
    fake: FakeDaemon,
    view: Entity<SettingsWindow>,
    store: Entity<Store>,
}

async fn open(
    cx: &mut TestAppContext,
    setup: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    setup(&fake);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.has_bridges_snapshot()).await;
    let (view, cx) = rooted_live("gitlab", cx).await;
    cx.simulate_resize(size(px(1440.), px(3000.)));
    let o = Open {
        _dir: dir,
        fake,
        view,
        store,
    };
    o.done(cx).await;
    (o, cx)
}
impl Open {
    async fn done(&self, cx: &mut VisualTestContext) {
        until(&self.view, cx, |v| v.projects.pending == Pending::Idle).await;
        cx.run_until_parked();
    }
    fn calls(&self, method: &str) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }
    fn draft(&self, cx: &mut VisualTestContext) {
        self.view.read_with(cx, |v, cx| {
            let fields = v.projects.editor.as_ref().unwrap().fields.as_ref().unwrap();
            assert!(
                fields[0].read(cx).value() == PROJECT && fields[1].read(cx).value() == DIRECTORY
            );
        })
    }
}

fn enter(cx: &mut VisualTestContext, project: &str, directory: &str) {
    click(cx, "project-add");
    assert!(cx.debug_bounds("project-ref").is_some());
    cx.simulate_input(project);
    click(cx, "project-directory");
    cx.simulate_input(directory);
    click(cx, "project-review");
}
fn key(cx: &mut VisualTestContext, key: &'static str, held: bool) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: held,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}
#[gpui::test]
async fn opening_a_project_needs_consent_before_any_write(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    assert_eq!(
        o.calls(READ),
        [json!({"bridge":"gitlab"}), json!({"bridge":"gitlab"})]
    );
    enter(cx, PROJECT, DIRECTORY);
    assert!(cx.debug_bounds("project-consent").is_some());
    cx.simulate_keystrokes("enter");
    assert!(!o.view.read_with(cx, |v, _| v.projects.editing()));
    assert!(o.calls(APPLY).is_empty());
    enter(cx, PROJECT, DIRECTORY);
    cx.simulate_keystrokes("tab");
    key(cx, "enter", true);
    key(cx, "space", true);
    assert!(o.calls(APPLY).is_empty());
    key(cx, "enter", false);
    o.done(cx).await;
    assert_eq!(
        o.calls(APPLY),
        [
            json!({"bridge":"gitlab","revision":"review_21","change":{"op":"connect","project":PROJECT,"directory":DIRECTORY}})
        ]
    );
    assert!(cx.debug_bounds("project-remove").is_some());
    assert_eq!(o.calls(READ).len(), 4);
}

#[gpui::test]
async fn disabled_bridge_can_still_disconnect_exact_mapping(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        declare(d, |b| {
            b["enabled"] = json!(false);
            b["hello"] = Value::Null;
        });
        d.answer_with(READ, Response::ok(0, &connected()).unwrap());
        d.answer_with(
            APPLY,
            Response::ok(
                0,
                &json!({"bridge":"gitlab","revision":"review_23","projects":[]}),
            )
            .unwrap(),
        );
    })
    .await;
    assert!(cx.debug_bounds("project-add").is_none());
    click(cx, "project-remove");
    assert!(cx.debug_bounds("project-consent").is_some());
    assert!(o.calls(APPLY).is_empty());
    click(cx, "project-confirm");
    o.done(cx).await;
    assert_eq!(
        o.calls(APPLY),
        [
            json!({"bridge":"gitlab","revision":"review_22","change":{"op":"disconnect","project":PROJECT,"id":connected()["projects"][0]["id"]}})
        ]
    );
    assert!(cx.debug_bounds("project-remove").is_none());
}

#[gpui::test]
async fn the_head_guard_is_required_even_with_object_and_diff(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        declare(d, |b| {
            for a in b["hello"]["action_kinds"].as_array_mut().unwrap() {
                if a["kind"] == "change.comment" {
                    a["preconditions"] = json!(["exists"]);
                }
            }
        });
        d.answer_with(READ, Response::ok(0, &connected()).unwrap());
    })
    .await;
    assert!(cx.debug_bounds("project-add").is_none());
    assert!(cx.debug_bounds("project-remove").is_some());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn refuses_inferred_or_wrong_system_projects_and_relative_paths(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    for (project, path) in [
        ("pay/api", DIRECTORY),
        ("other:project:pay/api", DIRECTORY),
        ("gitlab:project:pay/api!9", DIRECTORY),
        (PROJECT, "relative.git"),
        (PROJECT, "/tmp/../fake.git"),
    ] {
        enter(cx, project, path);
        assert!(cx.debug_bounds("project-consent").is_none());
        assert!(cx.debug_bounds("project-note").is_some());
        click(cx, "project-cancel");
    }
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn refusal_keeps_the_draft_and_reload_never_submits(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "private")),
        )
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    o.done(cx).await;
    o.draft(cx);
    click(cx, "project-reload");
    o.done(cx).await;
    o.draft(cx);
    assert!(cx.debug_bounds("project-review").is_some());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn no_decide_no_directories(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
            )
            .unwrap(),
        )
    })
    .await;
    assert!(o.calls(READ).is_empty() && o.calls(APPLY).is_empty());
    assert!(cx.debug_bounds("project-add").is_none());
}

#[gpui::test]
async fn changed_mapping_is_never_disconnected_in_place_of_the_original(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(READ, Response::ok(0, &connected()).unwrap())
    })
    .await;
    click(cx, "project-remove");
    let mut next = connected();
    next["projects"][0]["id"] = json!("repo_01JFP000000000000000000002");
    o.fake.answer_with(READ, Response::ok(0, &next).unwrap());
    click(cx, "project-confirm");
    o.done(cx).await;
    assert!(cx.debug_bounds("project-confirm").is_none());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn consent_is_bound_to_one_registration_even_during_the_check(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    enter(cx, PROJECT, DIRECTORY);
    o.fake.silence(READ);
    click(cx, "project-confirm");
    assert!(o.fake.wait_for(READ, 3));
    let id = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == READ)
        .nth(2)
        .unwrap()
        .id;
    let mut b = o.store.read_with(cx, |s, _| {
        s.bridges()
            .iter()
            .find(|b| b.id.as_str() == "gitlab")
            .unwrap()
            .clone()
    });
    b.registered_at = "2026-12-15T11:23:00Z".parse().unwrap();
    let push = json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}});
    let response =
        json!({"id":id,"result":{"bridge":"gitlab","revision":"review_21","projects":[]}});
    o.fake
        .send(format!("{push}\n{response}\n").as_bytes())
        .unwrap();
    until(&o.view, cx, |v| {
        v.projects.editor.as_ref().is_some_and(|e| e.replaced)
    })
    .await;
    cx.run_until_parked();
    o.draft(cx);
    assert!(
        cx.debug_bounds("project-review").is_none() && cx.debug_bounds("project-confirm").is_none()
    );
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn an_unknown_method_stays_read_only(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "private")),
        )
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    o.done(cx).await;
    o.draft(cx);
    assert!(cx.debug_bounds("project-confirm").is_none());
    click(cx, "project-cancel");
    cx.update(|w, cx| {
        o.view.update(cx, |v, cx| {
            v.show(Page::General, w, cx);
            v.show(Page::Bridge("gitlab".parse().unwrap()), w, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("project-add").is_none());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn lost_write_needs_a_read_and_new_consent(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| d.silence(APPLY)).await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    until(&o.view, cx, |v| v.projects.pending == Pending::Write).await;
    assert!(o.fake.wait_for(APPLY, 1));
    o.fake.hang_up();
    until(&o.store, cx, |s| !s.client().live()).await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&o.store, cx, |s| s.has_bridges_snapshot()).await;
    cx.run_until_parked();
    o.draft(cx);
    assert_eq!(o.calls(READ).len(), 4);
    assert_eq!(o.view.read_with(cx, |v, _| v.projects.note), Some(UNKNOWN));
    click(cx, "project-reload");
    o.done(cx).await;
    o.draft(cx);
    assert!(cx.debug_bounds("project-confirm").is_none());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn a_redirect_cannot_take_an_incomplete_form_or_confirmation(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    click(cx, "project-add");
    cx.simulate_input(PROJECT);
    cx.simulate_keystrokes("tab");
    cx.simulate_input(DIRECTORY);
    for confirming in [false, true] {
        if confirming {
            cx.simulate_keystrokes("tab tab enter")
        }
        cx.update(|w, cx| {
            o.view.update(cx, |v, cx| {
                v.show(Page::General, w, cx);
                v.save_page(w, cx);
                assert_eq!(v.page, Page::Bridge("gitlab".parse().unwrap()));
            })
        });
        cx.run_until_parked();
        o.draft(cx);
        let button = if confirming {
            "project-confirm"
        } else {
            "project-review"
        };
        let bounds = cx.debug_bounds(button).unwrap();
        assert!(bounds.right() < px(720.) && bounds.bottom() < px(600.));
    }
    assert!(o.calls(APPLY).is_empty());
    assert!(o.calls("bridges.settings_put").is_empty());
}

#[gpui::test]
async fn stale_revision_and_cancel_during_check_are_inert(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    enter(cx, PROJECT, DIRECTORY);
    o.fake.answer_with(
        READ,
        Response::ok(
            0,
            &json!({"bridge":"gitlab","revision":"different","projects":[]}),
        )
        .unwrap(),
    );
    click(cx, "project-confirm");
    o.done(cx).await;
    assert_eq!(o.view.read_with(cx, |v, _| v.projects.note), Some(CHANGED));
    click(cx, "project-reload");
    o.done(cx).await;
    click(cx, "project-review");
    o.fake.silence(READ);
    click(cx, "project-confirm");
    assert!(o.fake.wait_for(READ, 7));
    click(cx, "project-cancel");
    let id = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == READ)
        .nth(6)
        .unwrap()
        .id;
    let response =
        json!({"id":id,"result":{"bridge":"gitlab","revision":"different","projects":[]}});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    cx.run_until_parked();
    assert!(o.calls(APPLY).is_empty());
    assert!(cx.debug_bounds("project-add").is_some());
}

#[gpui::test]
async fn cancelling_a_reload_does_not_restore_a_stale_list(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::Conflict, "private")),
        )
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    o.done(cx).await;
    o.fake.silence(READ);
    click(cx, "project-reload");
    assert!(o.fake.wait_for(READ, 5));
    click(cx, "project-cancel");
    assert!(cx.debug_bounds("project-add").is_none());
    assert!(cx.debug_bounds("project-reload").is_some());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn missing_read_method_only_explains_why_projects_are_unavailable(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            READ,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "private")),
        )
    })
    .await;
    assert_eq!(
        o.view.read_with(cx, |v, _| v.projects.note),
        Some(UNSUPPORTED)
    );
    assert!(cx.debug_bounds("project-add").is_none());
    assert!(cx.debug_bounds("project-reload").is_none());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn an_unexpected_success_never_installs_an_unrelated_directory(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut result = connected();
        result["projects"][0]["directory"] = json!("/different.git");
        d.answer_with(APPLY, Response::ok(0, &result).unwrap());
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    o.done(cx).await;
    assert_eq!(o.view.read_with(cx, |v, _| v.projects.note), Some(UNKNOWN));
    o.draft(cx);
    assert!(cx.debug_bounds("project-remove").is_none());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn losing_decide_while_confirming_cannot_send_or_read_again(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    enter(cx, PROJECT, DIRECTORY);
    o.fake.set_hello(
        Response::ok(
            0,
            &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
        )
        .unwrap(),
    );
    o.fake.hang_up();
    until(&o.store, cx, |s| !s.client().live()).await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&o.store, cx, |s| s.has_bridges_snapshot()).await;
    cx.run_until_parked();
    o.draft(cx);
    assert!(cx.debug_bounds("project-confirm").is_none());
    assert!(cx.debug_bounds("project-reload").is_none());
    assert_eq!(o.calls(READ).len(), 2);
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn every_required_declaration_and_a_working_bridge_are_needed(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    let b = o.store.read_with(cx, |s, _| {
        s.bridges()
            .iter()
            .find(|b| b.id.as_str() == "gitlab")
            .unwrap()
            .clone()
    });
    assert!(available(&b));
    for kind in ["object", "change.diff", "change.comment"] {
        let mut missing = b.clone();
        let h = missing.hello.as_mut().unwrap();
        h.action_kinds.retain(|a| a.kind.as_str() != kind);
        h.request_kinds.retain(|a| a.kind.as_str() != kind);
        assert!(!available(&missing));
    }
    let mut disabled = b;
    disabled.enabled = false;
    assert!(!available(&disabled));
    let mut malformed = connected();
    let duplicate = malformed["projects"][0].clone();
    malformed["projects"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(!valid(
        &serde_json::from_value(malformed).unwrap(),
        &disabled
    ));
}

#[gpui::test]
async fn a_reply_for_another_bridge_cannot_add_a_section_to_slack(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    cx.update(|w, cx| {
        o.view.update(cx, |v, cx| {
            v.show(Page::Bridge("slack".parse().unwrap()), w, cx)
        })
    });
    o.done(cx).await;
    assert!(cx.debug_bounds("review-projects").is_none());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn lead_a_write_reported_as_an_internal_failure_has_an_unknown_outcome(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "private")),
        );
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    click(cx, "project-confirm");
    o.done(cx).await;
    assert_eq!(o.view.read_with(cx, |v, _| v.projects.note), Some(UNKNOWN));
    o.draft(cx);
    click(cx, "project-reload");
    o.done(cx).await;
    assert_eq!(o.calls(APPLY).len(), 1);
    assert!(cx.debug_bounds("project-confirm").is_none());
}

#[gpui::test]
async fn lead_a_disabled_bridge_can_reload_after_the_initial_read_fails(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        declare(d, |b| {
            b["enabled"] = json!(false);
            b["hello"] = Value::Null;
        });
        d.answer_with(
            READ,
            Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "private")),
        );
    })
    .await;
    assert_eq!(o.calls(READ).len(), 1);
    o.fake
        .answer_with(READ, Response::ok(0, &connected()).unwrap());
    assert!(cx.debug_bounds("project-reload").is_some());
    click(cx, "project-reload");
    o.done(cx).await;
    assert!(cx.debug_bounds("project-add").is_none());
    assert!(cx.debug_bounds("project-remove").is_some());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn future_apply_error_keeps_the_draft_and_requires_a_deliberate_read(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            APPLY,
            Response::error(
                0,
                ApiError::new(ApiErrorCode::Other("new_code".into()), "private"),
            ),
        );
    })
    .await;
    enter(cx, PROJECT, DIRECTORY);
    cx.simulate_keystrokes("tab enter");
    o.done(cx).await;
    assert_eq!(o.view.read_with(cx, |v, _| v.projects.note), Some(UNKNOWN));
    assert!(cx.debug_bounds("project-review").is_none());
    assert!(cx.debug_bounds("project-confirm").is_none());
    cx.simulate_keystrokes("tab");
    key(cx, "enter", true);
    key(cx, "space", true);
    assert_eq!(o.calls(READ).len(), 4);
    o.draft(cx);
    key(cx, "enter", false);
    o.done(cx).await;
    key(cx, "enter", true);
    o.draft(cx);
    assert_eq!(o.calls(READ).len(), 6);
    assert_eq!(o.calls(APPLY).len(), 1);
    assert!(cx.debug_bounds("project-review").is_some());
    assert!(cx.debug_bounds("project-confirm").is_none());
}

#[gpui::test]
async fn a_disabled_bridge_only_keeps_recovery_while_its_listing_is_unknown(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, |d| {
        declare(d, |b| {
            b["enabled"] = json!(false);
            b["hello"] = Value::Null;
        });
        d.answer_with(
            READ,
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "private")),
        );
    })
    .await;
    assert!(cx.debug_bounds("project-add").is_none());
    assert!(cx.debug_bounds("project-remove").is_none());
    let empty = json!({"bridge":"gitlab","revision":"empty","projects":[]});
    o.fake.silence(READ);
    click(cx, "project-reload");
    assert!(o.fake.wait_for(READ, 2));
    assert!(cx.debug_bounds("review-projects").is_some());
    assert!(cx.debug_bounds("project-reload").is_none());
    let id = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == READ)
        .nth(1)
        .unwrap()
        .id;
    o.fake.answer_with(READ, Response::ok(0, &empty).unwrap());
    let response = json!({"id":id,"result":empty});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    o.done(cx).await;
    assert!(cx.debug_bounds("review-projects").is_none());
    o.fake.answer_with(
        READ,
        Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "private")),
    );
    cx.update(|w, cx| {
        o.view.update(cx, |v, cx| {
            v.show(Page::General, w, cx);
            v.show(Page::Bridge("gitlab".parse().unwrap()), w, cx);
        })
    });
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 4);
    assert!(cx.debug_bounds("review-projects").is_none());
    assert!(o.calls(APPLY).is_empty());
}
