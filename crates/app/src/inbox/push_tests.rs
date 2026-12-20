//! git.push's card: everything that leaves the machine, Approve alone, and each outcome.
use std::path::Path;

use armageddon_proto::local_api::proposals::Proposal;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;
use jiff::tz::TimeZone;
use serde_json::{Value, json};

use super::*;
use crate::clock::Clock;
use crate::inbox::card::{Approval, Card, Size};
use crate::inbox::flow::probe;
use crate::inbox::preview::Facts;
use crate::inbox::state_line;

const PENDING: usize = 0;
const RICH: usize = 1;
const SENT: usize = 2;
const NOT_SENT: usize = 3;

/// `fixtures/app/push.json`: the golden pending push, the rich diff, Pushed and Not sent.
pub(crate) fn pushes() -> Vec<Proposal> {
    let v: Value =
        serde_json::from_str(include_str!("../../../../fixtures/app/push.json")).unwrap();
    serde_json::from_value(v["proposals"].clone()).unwrap()
}

fn push(n: usize, change: impl FnOnce(&mut Value)) -> Proposal {
    let mut v = json!(pushes()[n]);
    change(&mut v);
    serde_json::from_value(v).unwrap()
}

#[test]
fn every_fixture_is_a_push_the_daemon_would_offer() {
    for (i, p) in pushes().iter().enumerate() {
        let d = p.action.as_ref().unwrap();
        assert!(payload(p).is_some(), "{i}");
        assert!(diff(p).is_some(), "{i}");
        assert_eq!(
            p.payload_hash().unwrap().unwrap(),
            d.payload_hash,
            "{i}: the payload's hash"
        );
        let armageddon_proto::local_api::proposals::What::Action(a) = &p.brief.what else {
            panic!()
        };
        assert_eq!(a.gist, d.payload, "{i}: the gist is the whole payload");
    }
    // The rich diff has every kind of file the card words.
    let rich = &pushes()[RICH];
    let d = diff(rich).unwrap();
    let words: Vec<_> = d.files.iter().map(file_words).collect();
    assert_eq!(
        words,
        [
            Some("New file · Binary file".to_owned()),
            Some("Now executable".to_owned()),
            Some("Deleted".to_owned()),
            None,
            None,
        ]
    );
    assert_eq!(d.left_out.len(), 2);
}

#[test]
fn a_file_says_only_what_isnt_a_change_of_lines() {
    let file = |v: Value| -> PushFile { serde_json::from_value(v).unwrap() };
    for (v, want) in [
        (
            json!({"path":"a","status":"added","new_mode":"executable","hunks":[{"lines":[{"new":1,"text":"x"}]}]}),
            Some("New executable file"),
        ),
        (
            json!({"path":"a","status":"modified","old_mode":"executable","new_mode":"regular"}),
            Some("No longer executable"),
        ),
        (
            json!({"path":"a","status":"modified","old_mode":"regular","new_mode":"regular","binary":true}),
            Some("Binary file"),
        ),
        (
            json!({"path":"a","status":"deleted","old_mode":"executable","binary":true}),
            Some("Deleted · Binary file"),
        ),
    ] {
        assert_eq!(file_words(&file(v)).as_deref(), want);
    }
}

#[test]
fn the_title_names_the_mr_from_the_payload_or_the_gist() {
    let p = &pushes()[PENDING];
    assert_eq!(title(p), "Push a fix for pay/api!120");
    assert_eq!(
        crate::inbox::title::title(p, None),
        "Push a fix for pay/api!120"
    );
    let row = Proposal {
        brief: p.brief.clone(),
        action: None,
    };
    assert_eq!(title(&row), "Push a fix for pay/api!120");
    let mut v = json!(row);
    v["brief"]["what"]["gist"]
        .as_object_mut()
        .unwrap()
        .remove("change");
    assert_eq!(title(&serde_json::from_value(v).unwrap()), "Push a fix");
}

#[test]
fn the_committer_shows_only_when_it_isnt_the_author() {
    assert_eq!(committer(&payload(&pushes()[PENDING]).unwrap()), None);
    assert_eq!(
        committer(&payload(&pushes()[RICH]).unwrap()).as_deref(),
        Some("Committed by Armageddon Coder <coder@zed.local>")
    );
}

/// The push as the Inbox's card, in a window, with the app fixtures' bridges and time.
pub(crate) fn opened(
    cx: &mut TestAppContext,
    p: Proposal,
) -> (Entity<Card>, &mut VisualTestContext) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
    let fixture = crate::fixture::load(&dir.join("cards.json")).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        cx.set_global(Clock::Fixed(fixture.now));
    });
    let bridges = fixture.api.bridges.clone();
    let mut card = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let c = cx.new(|cx| Card::new(p, &bridges, Size::Full, cx));
        card = Some(c.clone());
        Root::new(c, window, cx)
    });
    cx.run_until_parked();
    (card.unwrap(), cx)
}

fn drawn(cx: &mut VisualTestContext) -> String {
    probe::take();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    probe::take()
        .into_iter()
        .map(|d| d.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[gpui::test]
fn the_card_shows_everything_that_leaves_the_machine(cx: &mut TestAppContext) {
    let p = push(RICH, |v| {
        // A character that would hide itself is drawn as its escape.
        let m = "Round prorated amounts half up\u{202e}\n";
        v["action"]["payload"]["message"] = json!(m);
    });
    let (_, cx) = opened(cx, p);
    let text = drawn(cx);
    for want in [
        "ssh://git@gitlab.acme.dev/pay/api.git",
        "billing-minor-units",
        "Round prorated amounts half up\\u{202e}",
        "assets/invoice-logo.png",
        "scripts/release.sh",
        "src/billing/legacy.rs",
        ".env.local",
        "target/proration.log",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!text.contains('\u{202e}'));
    for id in [
        "push-to",
        "push-committer",
        "push-file-0",
        "push-file-4",
        "push-crlf",
        "push-no-newline",
        "push-left-out",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id}");
    }
    assert!(cx.debug_bounds("push-file-5").is_none());
    // Every line of every hunk is drawn: the deleted file's four, both hunks of proration.rs.
    for id in [
        "push-line-2-0-3",
        "push-line-3-0-2",
        "push-line-3-1-5",
        "push-line-4-0-2",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id}");
    }
    assert!(cx.debug_bounds("push-line-2-0-4").is_none());
    assert!(cx.debug_bounds("push-unshown").is_none());
}

#[gpui::test]
fn the_golden_push_has_no_committer_line_left_out_or_markers(cx: &mut TestAppContext) {
    let (_, cx) = opened(cx, pushes()[PENDING].clone());
    for id in [
        "push-committer",
        "push-left-out",
        "push-crlf",
        "push-no-newline",
    ] {
        assert!(cx.debug_bounds(id).is_none(), "{id}");
    }
    assert!(cx.debug_bounds("push-file-1").is_some());
}

#[gpui::test]
fn approve_is_its_only_action_and_approves_what_is_shown(cx: &mut TestAppContext) {
    let p = pushes()[PENDING].clone();
    let id = p.brief.id.as_str().to_owned();
    let hash = p.action.as_ref().unwrap().payload_hash;
    let (card, cx) = opened(cx, p);
    assert!(cx.debug_bounds(format!("{id}-approve").leak()).is_some());
    assert!(cx.debug_bounds(format!("{id}-edit").leak()).is_none());
    card.read_with(cx, |c, cx| {
        assert!(!c.editable());
        let Some(Approval::Approve(a)) = c.approval(cx) else {
            panic!("Approve")
        };
        assert_eq!((a.revision, a.payload_hash), (1, hash));
        let tz = TimeZone::UTC;
        let meta = c.meta(&c.facts(&tz, cx), cx);
        assert_eq!(meta, ["GitLab", "pay/api"]);
    });
}

#[gpui::test]
fn a_push_without_its_whole_diff_cannot_be_approved(cx: &mut TestAppContext) {
    let p = push(PENDING, |v| {
        v["action"]["context"]
            .as_object_mut()
            .unwrap()
            .remove("push");
    });
    let (card, cx) = opened(cx, p);
    assert!(cx.debug_bounds("push-unshown").is_some());
    assert!(cx.debug_bounds("push-file-0").is_none());
    card.read_with(cx, |c, cx| assert!(c.approval(cx).is_none()));
}

#[gpui::test]
fn a_payload_with_a_field_the_card_doesnt_show_cannot_be_approved(cx: &mut TestAppContext) {
    let p = push(PENDING, |v| {
        v["action"]["payload"]["force"] = json!(true);
    });
    let (card, cx) = opened(cx, p);
    assert!(cx.debug_bounds("push-unshown").is_some());
    assert!(cx.debug_bounds("push-to").is_none());
    card.read_with(cx, |c, cx| assert!(c.approval(cx).is_none()));
}

#[gpui::test]
fn a_bad_line_in_the_diff_is_unshown(cx: &mut TestAppContext) {
    let p = push(PENDING, |v| {
        v["action"]["context"]["push"]["files"][0]["hunks"][0]["lines"][0]["text"] =
            json!("two\nlines");
    });
    let (card, cx) = opened(cx, p);
    assert!(cx.debug_bounds("push-unshown").is_some());
    card.read_with(cx, |c, cx| assert!(c.approval(cx).is_none()));
}

fn line_of(p: &Proposal) -> Option<String> {
    let tz = TimeZone::UTC;
    let f = Facts {
        proposal: p,
        hello: None,
        now: "2026-12-15T11:32:00Z".parse().unwrap(),
        tz: &tz,
    };
    state_line::line(&f).map(|l| {
        let buttons: Vec<_> = l.buttons.iter().map(|(b, _)| b.as_str()).collect();
        format!(
            "{}{}{} [{}]",
            l.bold,
            l.rest,
            l.link.unwrap_or_default(),
            buttons.join(" ")
        )
    })
}

#[test]
fn each_outcome_says_what_happened_to_the_push() {
    let approval = json!(pushes()[SENT].brief.state)["approval"].clone();
    let with = |state: Value| {
        push(PENDING, |v| {
            v["brief"]["state"] = state;
        })
    };
    let cases = [
        (pushes()[PENDING].clone(), None),
        (
            with(json!({"state":"sending","approval":approval,"step":"sent"})),
            Some("Pushing… []"),
        ),
        (pushes()[SENT].clone(), Some("Pushed at 11:31 []")),
        (
            pushes()[NOT_SENT].clone(),
            Some("Not sent: remote ref at (9f3b2d1) [Dismiss]"),
        ),
        (
            {
                let mut p = pushes()[NOT_SENT].clone();
                p.action.as_mut().unwrap().precondition_displays.push(
                    serde_json::from_value(json!({
                        "bridge": "gitlab",
                        "name": "remote_ref_at",
                        "about": "Branch head unchanged",
                        "value": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2"
                    }))
                    .unwrap(),
                );
                p
            },
            Some("Not sent: Branch head unchanged (9f3b2d1) [Dismiss]"),
        ),
        (
            with(
                json!({"state":"not_sent","approval":approval,"at":"2026-12-15T11:31:03Z","precondition":"remote_ref_at","by":"daemon"}),
            ),
            Some("Not sent: remote ref at failed [Dismiss]"),
        ),
        (
            with(
                json!({"state":"failed","approval":approval,"at":"2026-12-15T11:31:03Z","error":{"code":"unavailable","message":"the remote refused the connection"},"confirmed":"remote"}),
            ),
            Some("Not pushed: the remote refused the connection []"),
        ),
        (
            with(json!({"state":"unknown","approval":approval,"since":"2026-12-15T11:31:03Z"})),
            Some("Did it push? The branch couldn't be read back · Check in Gitlab [No Yes]"),
        ),
        (
            with(
                json!({"state":"unknown","approval":approval,"since":"2026-12-15T11:31:03Z","reason":"   "}),
            ),
            Some("Did it push? The branch couldn't be read back · Check in Gitlab [No Yes]"),
        ),
        (
            with(
                json!({"state":"unknown","approval":approval,"since":"2026-12-15T11:31:03Z","reason":"Permission denied (publickey)"}),
            ),
            Some("Did it push? Permission denied (publickey) · Check in Gitlab [No Yes]"),
        ),
        (
            with(
                json!({"state":"unknown","approval":approval,"since":"2026-12-15T11:31:03Z","reason":"fatal: bad\u{202e}ref"}),
            ),
            Some("Did it push? fatal: bad\\u{202e}ref · Check in Gitlab [No Yes]"),
        ),
    ];
    for (p, want) in cases {
        assert_eq!(line_of(&p).as_deref(), want, "{:?}", p.brief.state);
    }
}

/// A 200-char lost-push reason (the wire's `MAX_LABEL_CHARS` ceiling) stays inside the card and
/// keeps "Check in GitLab" and No / Yes reachable at both 1440×900 and 1024×680.
#[gpui::test]
fn a_max_length_lost_push_reason_wraps_inside_the_card(cx: &mut TestAppContext) {
    let approval = json!(pushes()[SENT].brief.state)["approval"].clone();
    let long = format!(
        "Permission denied (publickey): {}",
        "remote rejected pack ".repeat(10)
    )
    .chars()
    .take(armageddon_proto::local_api::bounds::MAX_LABEL_CHARS)
    .collect::<String>();
    assert_eq!(
        long.chars().count(),
        armageddon_proto::local_api::bounds::MAX_LABEL_CHARS
    );
    let p = push(PENDING, |v| {
        v["brief"]["state"] = json!({
            "state": "unknown",
            "approval": approval,
            "since": "2026-12-15T11:31:03Z",
            "reason": long,
        });
    });
    let id = p.brief.id.as_str().to_owned();
    let (_, cx) = opened(cx, p);
    for (w, h) in [(1440., 900.), (1024., 680.)] {
        cx.simulate_resize(gpui::size(gpui::px(w), gpui::px(h)));
        cx.run_until_parked();
        let no = cx
            .debug_bounds(format!("{id}-act-0").leak())
            .expect("No button");
        let yes = cx
            .debug_bounds(format!("{id}-act-1").leak())
            .expect("Yes button");
        assert!(no.right() <= yes.left(), "{w}: {no:?} {yes:?}");
        assert!(yes.right() <= gpui::px(w), "{w}: {yes:?}");
        assert!(state_line::tests::link_point(&id).is_some(), "{w}: link");
    }
}

/// A line longer than the card, with no space to break at, wraps inside it: never cut.
#[gpui::test]
fn a_line_wider_than_the_card_wraps_inside_it(cx: &mut TestAppContext) {
    let long = format!("    let key = \"{}\";", "k".repeat(400));
    let p = push(PENDING, |v| {
        v["action"]["context"]["push"]["files"][1]["hunks"][0]["lines"][1]["text"] = json!(long);
    });
    let (_, cx) = opened(cx, p);
    cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(680.)));
    cx.run_until_parked();
    let line = cx.debug_bounds("push-line-1-0-1").unwrap();
    let file = cx.debug_bounds("push-file-1").unwrap();
    assert!(line.size.height > gpui::px(40.), "{line:?}");
    assert!(line.right() <= file.right(), "{line:?} {file:?}");
}

/// Only a push waiting for you needs to say it can't be approved: a decided one without its
/// diff (Activity keeps it only for the approved revision) shows what it has, quietly.
#[gpui::test]
fn a_decided_push_without_its_diff_says_nothing_about_approving(cx: &mut TestAppContext) {
    let p = push(SENT, |v| {
        v["action"]["context"]
            .as_object_mut()
            .unwrap()
            .remove("push");
    });
    let (_, cx) = opened(cx, p);
    assert!(cx.debug_bounds("push-to").is_some());
    assert!(cx.debug_bounds("push-unshown").is_none());
    assert!(cx.debug_bounds("push-file-0").is_none());
}
