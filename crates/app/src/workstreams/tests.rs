//! Focused unit tests for the Option B Workstream Split View, promises, and write folders.

use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    Author, PlaybookRef, Proposal, ProposalBrief, ProposalOrigin, SubagentCapability, Suggestion,
    UnlinkEvent, What,
};
use armageddon_proto::local_api::workstreams::{
    Commitment, MAX_COMMITMENT_CHARS, MAX_NOTE_CHARS, MAX_WORKSTREAM_FOLDERS, Priority,
    WorkstreamState,
};
use armageddon_proto::local_api::{PlaybookId, ProposalId, SessionId, WorkstreamId};
use gpui::TestAppContext;
use jiff::civil::Date;

use super::folders::{remove_folder_at, validate_folder_path};
use super::header::{priority_name, state_name};
use super::notes_tab::{author_label, validate_note};
use super::promises::{parse_due, promise_counts, validate_promise};
use super::split::{WorkstreamSplit, WorkstreamTab};
use crate::inbox::card::{attribution_pill, autonomy_label, capability_label};
use crate::inbox::title;

#[test]
fn folder_validation_accepts_abs_paths_and_rejects_bad_inputs() {
    let existing = vec!["/home/dev/repo-a".to_owned()];
    assert_eq!(
        validate_folder_path("  /home/dev/repo-b  ", &existing),
        Ok("/home/dev/repo-b".to_owned())
    );
    assert!(validate_folder_path("", &existing).is_err());
    assert!(validate_folder_path("   ", &existing).is_err());
    assert!(validate_folder_path("relative/path", &existing).is_err());
    assert!(validate_folder_path("/home/dev/../etc", &existing).is_err());
    assert!(validate_folder_path("/home/dev/repo-a", &existing).is_err());

    let full: Vec<String> = (0..MAX_WORKSTREAM_FOLDERS)
        .map(|i| format!("/tmp/repo-{i}"))
        .collect();
    assert!(validate_folder_path("/tmp/one-more", &full).is_err());
}

#[test]
fn folder_removal_removes_exact_index() {
    let existing = vec!["/a".to_owned(), "/b".to_owned(), "/c".to_owned()];
    assert_eq!(
        remove_folder_at(&existing, 1),
        Some(vec!["/a".to_owned(), "/c".to_owned()])
    );
    assert_eq!(remove_folder_at(&existing, 3), None);
}

#[test]
fn promise_validation_and_counts_work() {
    let today: Date = "2026-12-20".parse().unwrap();
    assert_eq!(parse_due(""), Ok(None));
    assert_eq!(
        parse_due("2026-12-25"),
        Ok(Some("2026-12-25".parse().unwrap()))
    );
    assert!(parse_due("not-a-date").is_err());

    assert!(validate_promise("   ", "Dana", "").is_err());
    assert!(validate_promise(&"x".repeat(MAX_COMMITMENT_CHARS + 1), "", "").is_err());
    let (text, to, due) = validate_promise("  Ship fix  ", " Dana ", "2026-12-21").unwrap();
    assert_eq!(text, "Ship fix");
    assert_eq!(to.unwrap().name, "Dana");
    assert_eq!(due, Some("2026-12-21".parse().unwrap()));

    let mk = |due: Option<&str>, done: bool| Commitment {
        id: "cmt_01JFC000000000000000000001".parse().unwrap(),
        to: None,
        text: "p".into(),
        due: due.map(|d| d.parse().unwrap()),
        done_at: done.then(|| "2026-12-19T12:00:00Z".parse().unwrap()),
        created_at: "2026-12-18T12:00:00Z".parse().unwrap(),
    };
    let counts = promise_counts(
        &[
            mk(Some("2026-12-19"), false),
            mk(Some("2026-12-20"), false),
            mk(Some("2026-12-25"), false),
            mk(Some("2026-12-10"), true),
        ],
        today,
    );
    assert_eq!(counts.active, 3);
    assert_eq!(counts.overdue, 2);
}

#[test]
fn header_labels_match_expected_sentence_case() {
    assert_eq!(state_name(WorkstreamState::Next), "Next");
    assert_eq!(state_name(WorkstreamState::Doing), "Doing");
    assert_eq!(state_name(WorkstreamState::Waiting), "Waiting");
    assert_eq!(state_name(WorkstreamState::Done), "Done");
    assert_eq!(state_name(WorkstreamState::Archived), "Archived");
    assert_eq!(priority_name(Priority::Urgent), "Urgent");
    assert_eq!(priority_name(Priority::High), "High");
    assert_eq!(priority_name(Priority::Normal), "Normal");
    assert_eq!(priority_name(Priority::Low), "Low");
}

#[test]
fn suggestion_titles_and_playbook_attribution_pills() {
    let pb_id: PlaybookId = "pb_01JFP000000000000000000001".parse().unwrap();
    let prop_id: ProposalId = "prop_01JFP000000000000000000001".parse().unwrap();
    let mk_brief =
        |suggestion: Suggestion, playbook: Option<PlaybookRef>, origin: ProposalOrigin| {
            ProposalBrief {
                id: prop_id.clone(),
                workstream: None,
                created_at: "2026-12-20T12:00:00Z".parse().unwrap(),
                what: What::Suggestion(suggestion),
                about: None,
                place: None,
                cause: None,
                why_now: None,
                state: armageddon_proto::local_api::proposals::ProposalState::Pending,
                needs_you: true,
                breaks_through: None,
                playbook,
                origin,
            }
        };

    let pb_brief = mk_brief(
        Suggestion::SubagentLaunch {
            title: "Check logs".into(),
            task: "Inspect errors".into(),
            capability: SubagentCapability::ReadOnly,
            model: None,
            why: "Error spike".into(),
        },
        Some(PlaybookRef {
            id: pb_id.clone(),
            name: "PR comment fix".into(),
        }),
        ProposalOrigin::Playbook,
    );
    assert_eq!(
        attribution_pill(&pb_brief),
        Some("via \"PR comment fix\"".to_owned())
    );
    assert_eq!(
        title::title(
            &Proposal {
                brief: pb_brief,
                action: None
            },
            None
        ),
        "Launch subagent: Check logs"
    );

    let proactive = mk_brief(
        Suggestion::WorkstreamAddFolder {
            path: "/home/dev/api".into(),
            reason: "Needs edit access".into(),
        },
        None,
        ProposalOrigin::Proactive,
    );
    assert_eq!(attribution_pill(&proactive), Some("Proactive".to_owned()));
    assert_eq!(
        title::title(
            &Proposal {
                brief: proactive,
                action: None
            },
            None
        ),
        "Add folder /home/dev/api"
    );

    let chat = mk_brief(
        Suggestion::PlaybookCreate {
            name: "Deploy guard".into(),
            prompt: "Verify rollout".into(),
            autonomy: PlaybookAutonomy::AutonomousReadSubagents,
            model: None,
            reason: "Repeated check".into(),
        },
        None,
        ProposalOrigin::UserChat,
    );
    assert_eq!(attribution_pill(&chat), Some("From chat".to_owned()));
    assert_eq!(
        title::title(
            &Proposal {
                brief: chat,
                action: None
            },
            None
        ),
        "Create playbook “Deploy guard”"
    );

    let update = mk_brief(
        Suggestion::PlaybookUpdate {
            playbook_id: pb_id,
            name: "Triage\u{202e}".into(),
            prompt: "Updated prompt".into(),
            autonomy: PlaybookAutonomy::AutonomousWriteSubagents,
            model: None,
            reason: "Better accuracy".into(),
        },
        None,
        ProposalOrigin::System,
    );
    assert_eq!(attribution_pill(&update), None);
    let update_title = title::title(
        &Proposal {
            brief: update,
            action: None,
        },
        None,
    );
    assert!(update_title.contains("\\u{202e}"));

    let promise = mk_brief(
        Suggestion::PromiseAdd {
            to: None,
            text: "Reply by Friday".into(),
            due: Some("2026-12-25".parse().unwrap()),
        },
        None,
        ProposalOrigin::System,
    );
    assert_eq!(
        title::title(
            &Proposal {
                brief: promise,
                action: None
            },
            None
        ),
        "Track promise: Reply by Friday"
    );

    let archive = mk_brief(
        Suggestion::WorkstreamArchive {
            reason: "MR merged and Jira moved to Done.".into(),
        },
        None,
        ProposalOrigin::Proactive,
    );
    assert_eq!(attribution_pill(&archive), Some("Proactive".to_owned()));
    assert_eq!(
        title::title(
            &Proposal {
                brief: archive,
                action: None
            },
            None
        ),
        "Archive workstream"
    );

    let unlink_one = mk_brief(
        Suggestion::WorkstreamUnlinkEvents {
            events: vec![UnlinkEvent {
                bridge: "slack".parse().unwrap(),
                event_id: "slack:msg:C1:1.1".parse().unwrap(),
                label: Some("Dana: Lunch?".into()),
                occurred_at: None,
            }],
            reason: "Unrelated lunch chatter".into(),
        },
        None,
        ProposalOrigin::Proactive,
    );
    assert_eq!(
        title::title(
            &Proposal {
                brief: unlink_one,
                action: None
            },
            None
        ),
        "Unlink 1 event"
    );

    let unlink_two = mk_brief(
        Suggestion::WorkstreamUnlinkEvents {
            events: vec![
                UnlinkEvent {
                    bridge: "slack".parse().unwrap(),
                    event_id: "slack:msg:C1:1.1".parse().unwrap(),
                    label: Some("Dana: Lunch?".into()),
                    occurred_at: None,
                },
                UnlinkEvent {
                    bridge: "slack".parse().unwrap(),
                    event_id: "slack:msg:C1:1.2".parse().unwrap(),
                    label: Some("Sam: Tacos!".into()),
                    occurred_at: None,
                },
            ],
            reason: "Categorizer mistake".into(),
        },
        None,
        ProposalOrigin::Proactive,
    );
    assert_eq!(
        title::title(
            &Proposal {
                brief: unlink_two,
                action: None
            },
            None
        ),
        "Unlink 2 events"
    );

    assert_eq!(capability_label(SubagentCapability::ReadOnly), "Read-only");
    assert_eq!(
        capability_label(SubagentCapability::WriteFolders),
        "Write folders"
    );
    assert_eq!(
        autonomy_label(PlaybookAutonomy::ProposeOnly),
        "Propose only"
    );
    assert_eq!(
        autonomy_label(PlaybookAutonomy::AutonomousReadSubagents),
        "Auto read"
    );
    assert_eq!(
        autonomy_label(PlaybookAutonomy::AutonomousWriteSubagents),
        "Auto write"
    );
}

#[gpui::test]
fn split_routes_proposal_and_subagent_chips_and_toggles_chat(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
    });
    let ws_id: WorkstreamId = "ws_01JFW0000000000000000PAY42".parse().unwrap();
    let prop_id: ProposalId = "prop_01JFP000000000000000000009".parse().unwrap();
    let ses_id: SessionId = "ses_01JFN0000000000000000SUB01".parse().unwrap();

    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_id.clone(), w, cx));
    cx.run_until_parked();
    let body = cx.debug_bounds("ws-tab-content").unwrap();
    let chat = cx.debug_bounds("ws-lead-chat").unwrap();
    assert!(body.right() <= chat.left());
    assert!(cx.debug_bounds("ws-tab-Inbox").unwrap().bottom() <= body.top());
    split.read_with(cx, |s, _| {
        assert_eq!(s.tab(), WorkstreamTab::Inbox);
        assert!(!s.chat_collapsed());
    });

    split.update(cx, |s, cx| s.set_tab(WorkstreamTab::Events, cx));
    split.read_with(cx, |s, cx| {
        assert_eq!(s.tab(), WorkstreamTab::Events);
        assert_eq!(s.events_tab().read(cx).workstream_id(), Some(&ws_id));
        let params = s.events_tab().read(cx).list_params(None);
        assert_eq!(params.workstream_id, Some(ws_id.clone()));
        assert_eq!(params.status, None);
    });

    split.update(cx, |s, cx| s.set_tab(WorkstreamTab::Notes, cx));
    split.read_with(cx, |s, _| assert_eq!(s.tab(), WorkstreamTab::Notes));
    assert!(cx.debug_bounds("ws-tab-Notes").is_some());

    split.update(cx, |s, cx| s.set_tab(WorkstreamTab::Pins, cx));
    split.read_with(cx, |s, _| assert_eq!(s.tab(), WorkstreamTab::Pins));

    split.update(cx, |s, cx| s.open_proposal(prop_id, cx));
    split.read_with(cx, |s, _| assert_eq!(s.tab(), WorkstreamTab::Inbox));

    split.update(cx, |s, cx| {
        let win = s.agents_tab().clone();
        let _ = win;
        s.set_tab(WorkstreamTab::Activity, cx);
    });
    cx.update(|w, cx| {
        split.update(cx, |s, cx| s.open_subagent(ses_id.clone(), w, cx));
    });
    split.read_with(cx, |s, cx| {
        assert_eq!(s.tab(), WorkstreamTab::Agents);
        assert_eq!(s.agents_tab().read(cx).selected_id(), Some(&ses_id));
    });

    split.update(cx, |s, cx| s.toggle_chat(cx));
    split.read_with(cx, |s, _| assert!(s.chat_collapsed()));
}

#[gpui::test]
fn lead_chat_sidebar_resizes_by_dragging_and_persists_across_toggle_and_reset(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px, size};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
    });
    let ws_id: WorkstreamId = "ws_01JFW0000000000000000PAY42".parse().unwrap();
    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_id, w, cx));
    cx.simulate_resize(size(px(1280.), px(720.)));
    cx.run_until_parked();

    assert_eq!(
        cx.debug_bounds("ws-lead-chat").unwrap().size.width,
        px(340.)
    );

    let drag_by = |cx: &mut gpui::VisualTestContext, delta_x: f32| {
        let handle = cx.debug_bounds("ws-lead-chat-resize").unwrap();
        let start = handle.center();
        let end_x = f32::from(start.x) + delta_x;
        let mid_x = f32::from(start.x) + delta_x * 0.5;
        cx.simulate_event(MouseDownEvent {
            position: start,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.run_until_parked();
        for x in [mid_x, end_x] {
            cx.simulate_mouse_move(
                point(px(x), start.y),
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            cx.run_until_parked();
        }
        cx.simulate_event(MouseUpEvent {
            position: point(px(end_x), start.y),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        cx.run_until_parked();
    };

    // Drag left by 160 px to widen Lead chat from 340 px to 500 px.
    drag_by(cx, -160.);
    let chat = cx.debug_bounds("ws-lead-chat").unwrap();
    let body = cx.debug_bounds("ws-tab-content").unwrap();
    assert_eq!(chat.size.width, px(500.));
    assert_eq!(body.right(), chat.left());

    // Collapsing and showing Lead chat keeps the resized width.
    split.update(cx, |s, cx| s.toggle_chat(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("ws-lead-chat").is_none());
    split.update(cx, |s, cx| s.toggle_chat(cx));
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("ws-lead-chat").unwrap().size.width,
        px(500.)
    );

    // Drag far right clamps at LEAD_CHAT_MIN (280 px).
    drag_by(cx, 500.);
    assert_eq!(
        cx.debug_bounds("ws-lead-chat").unwrap().size.width,
        px(crate::sidebars::LEAD_CHAT_MIN)
    );

    // Drag far left clamps leaving WS_CONTENT_MIN (360 px) for tab content.
    drag_by(cx, -900.);
    let chat = cx.debug_bounds("ws-lead-chat").unwrap();
    let body = cx.debug_bounds("ws-tab-content").unwrap();
    assert_eq!(body.size.width, px(crate::sidebars::WS_CONTENT_MIN));
    assert_eq!(chat.size.width, px(1280. - crate::sidebars::WS_CONTENT_MIN));

    // Double-clicking the handle resets Lead chat back to the default width.
    let at = cx.debug_bounds("ws-lead-chat-resize").unwrap().center();
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count,
            first_mouse: false,
        });
        cx.run_until_parked();
        cx.simulate_event(MouseUpEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count,
        });
        cx.run_until_parked();
    }
    assert_eq!(
        cx.debug_bounds("ws-lead-chat").unwrap().size.width,
        px(340.)
    );
}

#[gpui::test]
fn workstream_events_tab_loads_linked_events_and_relinks_away(cx: &mut TestAppContext) {
    use armageddon_proto::local_api::wire::Response;
    use gpui::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    cx.executor().allow_parking();

    let dir = tempfile::tempdir().unwrap();
    let fake = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();

    let ws_a: WorkstreamId = "ws_01JFW0000000000000000PAY42".parse().unwrap();
    let ws_b: WorkstreamId = "ws_01JFW0000000000000000PAY57".parse().unwrap();
    let ws_snapshot = json!({
        "topic": "workstreams",
        "seq": 1,
        "snapshot": {
            "workstreams": [
                {"id": ws_a, "title": "PAY-42 Refunds", "state": "doing", "updated_at": "2026-12-15T11:00:00Z"},
                {"id": ws_b, "title": "PAY-57 Exports", "state": "next", "updated_at": "2026-12-15T10:00:00Z"}
            ]
        }
    });
    fake.handle("subscribe", move |r| {
        if r.params["topic"] == "workstreams" {
            return Some((Response::ok(r.id, &ws_snapshot).ok()?, vec![]));
        }
        None
    });

    let initial_rows = vec![
        json!({
            "event": {
                "bridge": "slack",
                "event": {
                    "id": "slack:msg:C1:100.1",
                    "kind": "message.channel",
                    "occurred_at": "2026-12-15T11:10:00Z",
                    "subject": "slack:msg:C1:100.1",
                    "text": "Unrelated lunch message"
                },
                "observed_at": "2026-12-15T11:10:01Z",
                "received_at": "2026-12-15T11:10:01Z",
                "revised_at": "2026-12-15T11:10:01Z",
                "revision": 1
            },
            "status": {
                "status": "linked",
                "workstreams": [{"id": ws_a, "title": "PAY-42 Refunds"}]
            },
            "why": "Categorizer linked"
        }),
        json!({
            "event": {
                "bridge": "slack",
                "event": {
                    "id": "slack:msg:C1:100.2",
                    "kind": "message.channel",
                    "occurred_at": "2026-12-15T11:12:00Z",
                    "subject": "slack:msg:C1:100.2",
                    "text": "PAY-42 rounding detail"
                },
                "observed_at": "2026-12-15T11:12:01Z",
                "received_at": "2026-12-15T11:12:01Z",
                "revised_at": "2026-12-15T11:12:01Z",
                "revision": 1
            },
            "status": {
                "status": "linked",
                "workstreams": [{"id": ws_a, "title": "PAY-42 Refunds"}]
            },
            "why": "Mentioned PAY-42"
        }),
        json!({
            "event": {
                "bridge": "jira",
                "event": {
                    "id": "jira:issue:PAY-57",
                    "kind": "ticket.created",
                    "occurred_at": "2026-12-15T11:05:00Z",
                    "subject": "jira:issue:PAY-57",
                    "text": "Export CSV fails"
                },
                "observed_at": "2026-12-15T11:05:01Z",
                "received_at": "2026-12-15T11:05:01Z",
                "revised_at": "2026-12-15T11:05:01Z",
                "revision": 1
            },
            "status": {
                "status": "linked",
                "workstreams": [{"id": ws_b, "title": "PAY-57 Exports"}]
            },
            "why": "PAY-57 ticket"
        }),
    ];
    let rows_state = Arc::new(Mutex::new(initial_rows));
    let relink_calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rows_list = rows_state.clone();
    fake.handle("events.list", move |r| {
        let ws = r.params["workstream_id"].as_str()?;
        let rows = rows_list.lock().ok()?;
        let items: Vec<Value> = rows
            .iter()
            .filter(|row| {
                row["status"]["workstreams"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|w| w["id"].as_str() == Some(ws)))
            })
            .cloned()
            .collect();
        Some((Response::ok(r.id, &json!({"items": items})).ok()?, vec![]))
    });
    let rows_relink = rows_state.clone();
    let relink_log = relink_calls.clone();
    let ws_a_str = ws_a.as_str().to_owned();
    let ws_b_str = ws_b.as_str().to_owned();
    fake.handle("events.relink", move |r| {
        relink_log.lock().ok()?.push(r.params.clone());
        let mut rows = rows_relink.lock().ok()?;
        let row = rows.iter_mut().find(|row| {
            row["event"]["bridge"] == r.params["bridge"]
                && row["event"]["event"]["id"] == r.params["event_id"]
        })?;
        let ids: Vec<String> = r.params["workstream_ids"]
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if ids.is_empty() {
            row["status"] = json!({"status": "discarded"});
        } else {
            let linked: Vec<Value> = ids
                .iter()
                .map(|id| {
                    let title = if id == &ws_a_str {
                        "PAY-42 Refunds"
                    } else if id == &ws_b_str {
                        "PAY-57 Exports"
                    } else {
                        id.as_str()
                    };
                    json!({"id": id, "title": title})
                })
                .collect();
            row["status"] = json!({"status": "linked", "workstreams": linked});
        }
        Some((Response::ok(r.id, &*row).ok()?, vec![]))
    });

    let config = crate::api::store::Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_millis(20)],
        start_patience: std::time::Duration::from_secs(2),
        binary: None,
        starter: Arc::new(|| Err(std::io::Error::other("test"))),
    };

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        cx.set_global(crate::clock::Clock::Fixed(
            "2026-12-15T11:24:00Z".parse().unwrap(),
        ));
        let store = cx.new(|cx| crate::api::store::Store::live(config, cx));
        cx.set_global(crate::api::store::StoreHandle(store));
    });

    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_a.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));

    let wait_until = |cx: &mut gpui::VisualTestContext,
                      pred: &dyn Fn(&mut gpui::VisualTestContext) -> bool| {
        for _ in 0..100 {
            cx.run_until_parked();
            if pred(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("condition not met in time");
    };

    // Wait for Store to connect with Operate capability and load workstream heads.
    wait_until(cx, &|cx| {
        cx.read(|cx| {
            crate::api::store::Store::global(cx).is_some_and(|s| {
                let s = s.read(cx);
                s.can(armageddon_proto::local_api::Capability::Operate)
                    && s.workstream_heads().len() == 2
            })
        })
    });

    // Click the Events tab and wait for PAY-42's 2 linked events (excluding PAY-57's event).
    let click_selector = |cx: &mut gpui::VisualTestContext, selector: &str| {
        let leaked: &'static str = Box::leak(selector.to_owned().into_boxed_str());
        let pos = cx
            .debug_bounds(leaked)
            .unwrap_or_else(|| panic!("missing selector {selector}"))
            .center();
        cx.simulate_event(MouseDownEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        cx.run_until_parked();
    };

    click_selector(cx, "ws-tab-Events");
    wait_until(cx, &|cx| {
        split.read_with(cx, |s, cx| {
            s.tab() == WorkstreamTab::Events && s.events_tab().read(cx).rows().len() == 2
        })
    });

    // Click Relink… on the unrelated lunch event, move it from PAY-42 to PAY-57, and save.
    let row_key = "slack-slack:msg:C1:100.1";
    click_selector(cx, &format!("events-relink-{row_key}"));
    click_selector(cx, &format!("events-relink-ws-{row_key}-{ws_a}"));
    click_selector(cx, &format!("events-relink-ws-{row_key}-{ws_b}"));
    click_selector(cx, &format!("events-relink-save-{row_key}"));

    // Wait for events.relink to complete and remove the moved event from PAY-42's Events tab.
    wait_until(cx, &|cx| {
        split.read_with(cx, |s, cx| s.events_tab().read(cx).rows().len() == 1)
    });

    split.read_with(cx, |s, cx| {
        let rows = s.events_tab().read(cx).rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event.event.id.as_str(), "slack:msg:C1:100.2");
    });

    let calls = relink_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["bridge"], "slack");
    assert_eq!(calls[0]["event_id"], "slack:msg:C1:100.1");
    assert_eq!(calls[0]["workstream_ids"], json!([ws_b]));
}

#[test]
fn note_author_labels_and_validation() {
    let ses: SessionId = "ses_01JFN000000000000000000001".parse().unwrap();
    assert_eq!(author_label(&Author::You), "You");
    assert_eq!(
        author_label(&Author::Lead {
            session: ses.clone()
        }),
        "Lead"
    );
    assert_eq!(
        author_label(&Author::Subagent {
            session: ses.clone(),
            label: "Coder".into(),
        }),
        "Coder"
    );
    assert_eq!(
        author_label(&Author::Subagent {
            session: ses.clone(),
            label: "   ".into(),
        }),
        "Subagent"
    );
    assert!(
        author_label(&Author::Subagent {
            session: ses,
            label: "Coder\u{202e}".into(),
        })
        .contains("\\u{202e}")
    );
    assert_eq!(author_label(&Author::Categorizer), "Categorizer");
    assert_eq!(author_label(&Author::Dev), "Dev");

    assert!(validate_note("").is_err());
    assert!(validate_note("   \n\t  ").is_err());
    assert_eq!(
        validate_note("  Line one\nLine two  "),
        Ok("Line one\nLine two".to_owned())
    );
    assert_eq!(
        validate_note(&"é".repeat(MAX_NOTE_CHARS)),
        Ok("é".repeat(MAX_NOTE_CHARS))
    );
    assert!(validate_note(&"x".repeat(MAX_NOTE_CHARS + 1)).is_err());
}

#[gpui::test]
fn workstream_notes_tab_loads_and_adds_notes(cx: &mut TestAppContext) {
    use armageddon_proto::local_api::wire::Response;
    use gpui::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    cx.executor().allow_parking();

    let dir = tempfile::tempdir().unwrap();
    let fake = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();

    let ws_id: WorkstreamId = "ws_01JFW0000000000000000PAY42".parse().unwrap();
    let ws_snapshot = json!({
        "topic": "workstreams",
        "seq": 1,
        "snapshot": {
            "workstreams": [
                {"id": ws_id, "title": "PAY-42 Refunds", "state": "doing", "updated_at": "2026-12-15T11:00:00Z"}
            ]
        }
    });
    fake.handle("subscribe", move |r| {
        if r.params["topic"] == "workstreams" {
            return Some((Response::ok(r.id, &ws_snapshot).ok()?, vec![]));
        }
        None
    });

    let notes_state = Arc::new(Mutex::new(vec![
        json!({
            "id": "note_01JFN000000000000000000002",
            "text": "Verified rounding edge case in pay/api!123.",
            "by": {"by": "lead", "session": "ses_01JFN0000000000000000LEAD1"},
            "at": "2026-12-15T11:10:00Z"
        }),
        json!({
            "id": "note_01JFN000000000000000000001",
            "text": "Finance wants half-up rounding.",
            "by": {"by": "subagent", "session": "ses_01JFN000000000000000CODER1", "label": "Coder"},
            "at": "2026-12-14T17:06:00Z"
        }),
    ]));
    let add_calls = Arc::new(Mutex::new(Vec::<Value>::new()));

    let notes_get = notes_state.clone();
    let ws_get = ws_id.clone();
    fake.handle("workstreams.get", move |r| {
        if r.params["id"] != ws_get.as_str() {
            return None;
        }
        let notes = notes_get.lock().ok()?.clone();
        let page = json!({
            "head": {
                "id": ws_get,
                "title": "PAY-42 Refunds",
                "state": "doing",
                "updated_at": "2026-12-15T11:10:00Z"
            },
            "notes": notes
        });
        Some((Response::ok(r.id, &page).ok()?, vec![]))
    });

    let notes_add = notes_state.clone();
    let add_log = add_calls.clone();
    fake.handle("workstreams.note", move |r| {
        add_log.lock().ok()?.push(r.params.clone());
        let note = json!({
            "id": "note_01JFN000000000000000000003",
            "text": r.params["text"],
            "by": {"by": "you"},
            "at": "2026-12-15T11:24:00Z"
        });
        notes_add.lock().ok()?.insert(0, note.clone());
        Some((Response::ok(r.id, &note).ok()?, vec![]))
    });

    let config = crate::api::store::Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_millis(20)],
        start_patience: std::time::Duration::from_secs(2),
        binary: None,
        starter: Arc::new(|| Err(std::io::Error::other("test"))),
    };

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        cx.set_global(crate::clock::Clock::Fixed(
            "2026-12-15T11:24:00Z".parse().unwrap(),
        ));
        let store = cx.new(|cx| crate::api::store::Store::live(config, cx));
        cx.set_global(crate::api::store::StoreHandle(store));
    });

    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_id.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));

    let wait_until = |cx: &mut gpui::VisualTestContext,
                      pred: &dyn Fn(&mut gpui::VisualTestContext) -> bool| {
        for _ in 0..100 {
            cx.run_until_parked();
            if pred(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("condition not met in time");
    };

    // Wait for Store connection and initial workstreams.get to populate Notes.
    wait_until(cx, &|cx| {
        split.read_with(cx, |s, cx| {
            crate::api::store::Store::global(cx).is_some_and(|st| {
                st.read(cx)
                    .can(armageddon_proto::local_api::Capability::Operate)
            }) && s.notes_tab().read(cx).notes().len() == 2
        })
    });

    let click_selector = |cx: &mut gpui::VisualTestContext, selector: &str| {
        let leaked: &'static str = Box::leak(selector.to_owned().into_boxed_str());
        let pos = cx
            .debug_bounds(leaked)
            .unwrap_or_else(|| panic!("missing selector {selector}"))
            .center();
        cx.simulate_event(MouseDownEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        cx.run_until_parked();
    };

    click_selector(cx, "ws-tab-Notes");
    split.read_with(cx, |s, _| assert_eq!(s.tab(), WorkstreamTab::Notes));
    assert!(
        cx.debug_bounds("ws-note-note_01JFN000000000000000000002")
            .is_some()
    );
    assert!(
        cx.debug_bounds("ws-note-note_01JFN000000000000000000001")
            .is_some()
    );

    // Submitting empty text surfaces a validation error without calling the daemon.
    click_selector(cx, "ws-note-save");
    split.read_with(cx, |s, cx| {
        assert!(s.notes_tab().read(cx).error().is_some());
    });
    assert!(add_calls.lock().unwrap().is_empty());

    // Enter a note and submit.
    cx.update(|w, cx| {
        let composer = split.read(cx).notes_tab().read(cx).composer().clone();
        composer.update(cx, |c, cx| {
            c.set_value("Check staging before Thursday release.".to_owned(), w, cx);
        });
    });
    cx.run_until_parked();
    click_selector(cx, "ws-note-save");

    wait_until(cx, &|cx| {
        split.read_with(cx, |s, cx| s.notes_tab().read(cx).notes().len() == 3)
    });

    split.read_with(cx, |s, cx| {
        let tab = s.notes_tab().read(cx);
        assert_eq!(tab.notes().len(), 3);
        assert_eq!(
            tab.notes()[0].text,
            "Check staging before Thursday release."
        );
        assert_eq!(tab.notes()[0].by, Author::You);
        assert_eq!(tab.composer().read(cx).value().as_ref(), "");
        assert_eq!(tab.error(), None);
        assert_eq!(tab.total_count(), 3);
    });
    assert!(
        cx.debug_bounds("ws-note-note_01JFN000000000000000000003")
            .is_some()
    );

    let calls = add_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], ws_id.as_str());
    assert_eq!(calls[0]["text"], "Check staging before Thursday release.");
}

#[test]
fn workstream_tools_helpers_handle_overrides_and_explicit_off() {
    use armageddon_proto::local_api::tools::{
        BuiltinToolSetting, ConfigurableTool, DiscoveredMcpServer, McpServerSetting, McpTransport,
        ToolMode, ToolPolicy, ToolPolicyOverride, WorkstreamTools,
    };

    assert_eq!(super::tools::tools_summary(0), "Tools");
    assert_eq!(super::tools::tools_summary(2), "Tools · 2");

    let global = ToolPolicy {
        builtins: vec![BuiltinToolSetting {
            tool: ConfigurableTool::Bash,
            mode: ToolMode::Ask,
        }],
        mcps: vec![McpServerSetting {
            server: "linear".into(),
            mode: ToolMode::Allow,
        }],
    };
    let mut overrides = ToolPolicyOverride::default();
    // Explicit Off overrides global Ask; mcp github overrides global Off -> Ask.
    super::tools::apply_builtin_override(
        &mut overrides,
        ConfigurableTool::Bash,
        Some(ToolMode::Off),
    );
    super::tools::apply_mcp_override(&mut overrides, "github", Some(ToolMode::Ask));
    assert_eq!(overrides.override_count(), 2);

    let effective = global.resolve(&overrides);
    assert_eq!(
        effective.builtin_mode(ConfigurableTool::Bash),
        ToolMode::Off
    );
    assert_eq!(effective.mcp_mode("linear"), ToolMode::Allow);
    assert_eq!(effective.mcp_mode("github"), ToolMode::Ask);

    // Clearing returns to inheriting global default.
    super::tools::apply_builtin_override(&mut overrides, ConfigurableTool::Bash, None);
    assert_eq!(overrides.override_count(), 1);
    assert_eq!(
        global
            .resolve(&overrides)
            .builtin_mode(ConfigurableTool::Bash),
        ToolMode::Ask
    );

    let data = WorkstreamTools {
        id: "ws_01JFAX3K6Q0W8M9V2B7N4C5D01".parse().unwrap(),
        overrides: overrides.clone(),
        effective: global.resolve(&overrides),
        global,
        discovered_mcps: vec![DiscoveredMcpServer {
            name: "docs".into(),
            transport: McpTransport::Http,
            summary: "https://docs.example.com".into(),
        }],
    };
    let names: Vec<String> = super::tools::workstream_mcp_names(&data)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, vec!["docs", "github", "linear"]);
}

#[gpui::test]
async fn workstream_tools_popover_opens_and_saves_override(cx: &mut TestAppContext) {
    use armageddon_proto::local_api::tools::{
        BuiltinToolSetting, ConfigurableTool, SetWorkstreamTools, ToolMode,
    };
    use gpui::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let fake = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let ws_id: WorkstreamId = "ws_01JFAX3K6Q0W8M9V2B7N4C5D01".parse().unwrap();

    let set_calls: Arc<Mutex<Vec<SetWorkstreamTools>>> = Arc::new(Mutex::new(Vec::new()));
    let set_calls_c = set_calls.clone();
    fake.handle("workstreams.tools_set", move |req| {
        let parsed: SetWorkstreamTools = serde_json::from_value(req.params.clone()).unwrap();
        set_calls_c.lock().unwrap().push(parsed.clone());
        let resp = armageddon_proto::local_api::Response::ok(
            req.id,
            &armageddon_proto::local_api::tools::WorkstreamTools {
                id: parsed.id,
                overrides: parsed.overrides.clone(),
                effective: Default::default(),
                global: Default::default(),
                discovered_mcps: Vec::new(),
            },
        )
        .unwrap();
        Some((resp, Vec::new()))
    });

    let config = crate::api::store::Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_millis(20)],
        start_patience: std::time::Duration::from_secs(2),
        binary: None,
        starter: Arc::new(|| Err(std::io::Error::other("test"))),
    };

    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        cx.set_global(crate::clock::Clock::Fixed(
            "2026-12-15T11:24:00Z".parse().unwrap(),
        ));
        let store = cx.new(|cx| crate::api::store::Store::live(config, cx));
        cx.set_global(crate::api::store::StoreHandle(store));
    });

    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_id.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));

    let wait_until = |cx: &mut gpui::VisualTestContext,
                      pred: &dyn Fn(&mut gpui::VisualTestContext) -> bool| {
        for _ in 0..100 {
            cx.run_until_parked();
            if pred(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("condition not met in time");
    };

    wait_until(cx, &|cx| {
        split.read_with(cx, |_, cx| {
            crate::api::store::Store::global(cx).is_some_and(|st| {
                st.read(cx)
                    .can(armageddon_proto::local_api::Capability::Decide)
            })
        })
    });

    let click_selector = |cx: &mut gpui::VisualTestContext, selector: &str| {
        let leaked: &'static str = Box::leak(selector.to_owned().into_boxed_str());
        let pos = cx
            .debug_bounds(leaked)
            .unwrap_or_else(|| panic!("missing selector {selector}"))
            .center();
        cx.simulate_event(MouseDownEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        cx.run_until_parked();
    };

    click_selector(cx, "ws-tools-btn");
    wait_until(cx, &|cx| cx.debug_bounds("ws-tool-bash-off").is_some());

    // Click Bash -> Off override and verify `workstreams.tools_set` fires with Bash=Off.
    click_selector(cx, "ws-tool-bash-off");
    wait_until(cx, &|_| !set_calls.lock().unwrap().is_empty());

    let calls = set_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, ws_id);
    assert!(calls[0].overrides.builtins.contains(&BuiltinToolSetting {
        tool: ConfigurableTool::Bash,
        mode: ToolMode::Off,
    }));
}
