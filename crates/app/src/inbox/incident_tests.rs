//! The outgoing Slack message and the evidence under it are separate.
use super::*;
use crate::inbox::{chart::drawn, flow::probe};
use armageddon_proto::local_api::proposals::What;
#[path = "incident_fixture.rs"]
mod fixture;
use fixture::Case;

fn open(case: Case, cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let mut p = cards().api.proposals[1].clone();
    case.prepare(&mut p);
    let d = p.action.as_ref().unwrap();
    d.context.check().unwrap();
    d.packet.check().unwrap();
    let (r, cx) = rig(
        id(4),
        move |p| {
            if p.brief.id == id(4) {
                case.prepare(p)
            }
        },
        |f| fixture::serve(f, &p),
        cx,
    );
    cx.update(|_, cx| cx.set_global(Clock::Fixed(case.now().parse().unwrap())));
    (r, cx)
}

fn readonly(r: &Rig) {
    for req in r.fake.received() {
        assert!(
            matches!(req.method.as_str(), "hello" | "subscribe" | "proposals.get"),
            "unexpected {}",
            req.method
        );
    }
}

#[gpui::test]
fn incident_midnight_keeps_every_qualification_visible(cx: &mut TestAppContext) {
    let (r, cx) = open(Case::Midnight, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    probe::take();
    drawn::start();
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let plot = drawn::take();
    let message = probe::take()
        .into_iter()
        .find(|d| d.text.starts_with("Splunk"))
        .unwrap();
    assert!(message.text.contains("2026-12-16"));
    assert!(message.text.contains("00:09"));
    assert!(
        message.link.is_none(),
        "coverage folded after six of {} lines",
        message.rows
    );
    assert!(message.right <= px(1024.));
    assert!(plot.line.is_some());
    assert!(plot.canvas.unwrap().top() >= message.bounds.bottom());
    readonly(&r);
}

#[gpui::test]
fn incident_keyboard_approval_only_names_the_message(cx: &mut TestAppContext) {
    let (r, cx) = open(Case::Latency, cx);
    let c = r.card(cx);
    cx.simulate_keystrokes("space");
    assert!(c.read_with(cx, |c, _| c.details_open()));
    cx.simulate_keystrokes("space");
    let text = concat!(
        "Splunk reported an alert at 2026-12-15 11:02 UTC (value 910, threshold 800). Current status is unknown. ",
        "Samples for Checkout p95 measured 910 ms at 11:02 UTC and 905.25 ms at 11:03 UTC. ",
        "Partial scan coverage from 10:59 UTC to 11:15 UTC. No scan data from 11:15 UTC to 11:24 UTC. Scan coverage has been stale since 11:14 UTC."
    );
    let payload = json!({"to":"slack:channel:C0456","text":text});
    let hash = c.read_with(cx, |c, cx| {
        assert_eq!(c.edited_payload(cx).unwrap(), payload);
        let d = c.proposal().action.as_ref().unwrap();
        armageddon_proto::PayloadHash::of("message.send", &payload, d.preconditions.as_map())
            .unwrap()
    });
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(!c.read_with(cx, |c, _| c.busy()));
    readonly(&r);
    cx.simulate_keystrokes("a");
    r.after("proposals.approve", 1, cx);
    assert_eq!(
        r.sent("proposals.approve")[0].params,
        json!({"id":id(4),"revision":1,"payload_hash":hash})
    );
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn incident_edit_keeps_the_chart_out_of_the_send(cx: &mut TestAppContext) {
    let (r, cx) = open(Case::Percent, cx);
    let c = r.card(cx);
    more::click(cx, "prop_01JFP000000000000000000004-more");
    more::enter(cx);
    assert!(cx.debug_bounds("raw").is_some());
    assert!(cx.debug_bounds("chart-window").is_some());
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    let words = "Errors fell from 1.4% to 1.25%. *Partial* coverage.";
    cx.simulate_input(words);
    cx.run_until_parked();
    assert!(cx.debug_bounds("chart-window").is_some());
    let payload = json!({"to":"slack:channel:C0456","text":words});
    let hash = c.read_with(cx, |c, cx| {
        assert_eq!(c.edited_payload(cx).unwrap(), payload);
        let d = c.proposal().action.as_ref().unwrap();
        armageddon_proto::PayloadHash::of("message.send", &payload, d.preconditions.as_map())
            .unwrap()
    });
    readonly(&r);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    r.after("proposals.edit_and_approve", 1, cx);
    assert_eq!(
        r.sent("proposals.edit_and_approve")[0].params,
        json!({"id":id(4),"base_revision":1,"payload":payload,"payload_hash":hash})
    );
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn incident_a_late_post_cannot_replace_the_edit_or_be_approved(cx: &mut TestAppContext) {
    let (r, cx) = open(Case::Latency, cx);
    let c = r.card(cx);
    type_reply(&r, cx);
    let edited = c.read_with(cx, |c, cx| c.edited_payload(cx).unwrap());
    let mut row = r.row(4, cx).unwrap();
    if let What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    let reads = refresh::bounded(&r, c.read_with(cx, |c, _| c.proposal().clone()));
    r.push_row(row, cx);
    refresh::idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(c.read_with(cx, |c, cx| c.outdated()
        && c.approval(cx).is_none()
        && c.edited_payload(cx) == Some(edited)));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    assert!(!c.read_with(cx, |c, _| c.busy()));
    readonly(&r);
}
