//! Focused unit tests for the Option B Workstream Split View, promises, and write folders.

use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    PlaybookRef, Proposal, ProposalBrief, ProposalOrigin, SubagentCapability, Suggestion, What,
};
use armageddon_proto::local_api::workstreams::{
    Commitment, MAX_COMMITMENT_CHARS, MAX_WORKSTREAM_FOLDERS, Priority, WorkstreamState,
};
use armageddon_proto::local_api::{PlaybookId, ProposalId, SessionId, WorkstreamId};
use gpui::TestAppContext;
use jiff::civil::Date;

use super::folders::{remove_folder_at, validate_folder_path};
use super::header::{priority_name, state_name};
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

    let (split, cx) = cx.add_window_view(|w, cx| WorkstreamSplit::new(ws_id, w, cx));
    cx.run_until_parked();
    let body = cx.debug_bounds("ws-tab-content").unwrap();
    let chat = cx.debug_bounds("ws-lead-chat").unwrap();
    assert!(body.right() <= chat.left());
    assert!(cx.debug_bounds("ws-tab-Inbox").unwrap().bottom() <= body.top());
    split.read_with(cx, |s, _| {
        assert_eq!(s.tab(), WorkstreamTab::Inbox);
        assert!(!s.chat_collapsed());
    });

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
