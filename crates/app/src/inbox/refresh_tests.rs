//! An Inbox push and a proposals.get reply need not agree yet.
use super::*;
use armageddon_proto::local_api::proposals::What;
use std::sync::atomic::AtomicUsize;

const GET: &str = "proposals.get";

fn at_revision(n: u8, revision: u32) -> Proposal {
    let mut p = cards()
        .api
        .proposals
        .into_iter()
        .find(|p| p.brief.id == id(n))
        .unwrap();
    let What::Action(a) = &mut p.brief.what else {
        panic!()
    };
    a.revision = revision;
    p
}

// Even a client retrying immediately can only receive three successful answers.
pub(super) fn bounded(r: &Rig, reply: Proposal) -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let calls = reads.clone();
    r.fake.handle(GET, move |req| {
        let answer = if calls.fetch_add(1, Ordering::SeqCst) < 3 {
            Response::ok(req.id, &reply).ok()?
        } else {
            Response::error(
                req.id,
                ApiError::new(ApiErrorCode::Unavailable, "read limit"),
            )
        };
        Some((answer, vec![]))
    });
    reads
}

pub(super) fn idle(r: &Rig, cx: &mut VisualTestContext) {
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, _| v.fetching.is_none())
    });
}

fn disagree(revision: u32, cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    let reads = bounded(&r, at_revision(2, revision));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.outdated() && c.approval(cx).is_none())
    );
    let unrelated = r.row(1, cx).unwrap();
    for _ in 0..3 {
        r.push_row(unrelated.clone(), cx);
        idle(&r, cx);
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    cx.simulate_keystrokes("a e");
    assert!(!r.card(cx).read_with(cx, |c, _| c.editing() || c.busy()));
    assert!(r.sent("proposals.approve").is_empty());
    let next = revision.max(2);
    let retry = bounded(&r, at_revision(2, next));
    r.push_row(at_revision(2, next).brief, cx);
    idle(&r, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == next && c.approval(cx).is_some())
    );
}

#[gpui::test]
fn ahead_waits_for_the_next_revision(cx: &mut TestAppContext) {
    disagree(3, cx);
}

#[gpui::test]
fn behind_waits_for_a_new_row_even_at_the_same_revision(cx: &mut TestAppContext) {
    disagree(1, cx);
}

#[gpui::test]
fn cold_selection_cannot_approve_an_ahead_detail(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let reads = bounded(&r, at_revision(2, 2));
    click_row(2, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(cached(&r, 2, cx), 0);
    let v = r.inbox(cx);
    assert!(v.read_with(cx, |v, _| v.shown_card().is_none() && v.failed.is_some()));
    cx.simulate_keystrokes("a");
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn a_cached_recheck_cannot_replace_the_card_with_a_future_payload(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    click_row(1, cx);
    shows(&r, 1, cx);
    idle(&r, cx);
    let reads = bounded(&r, at_revision(2, 3));
    click_row(2, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(cached(&r, 2, cx), 0);
    assert!(r.card(cx).read_with(cx, |c, cx| c.revision() == 1
        && c.outdated()
        && c.approval(cx).is_none()));
    assert!(cx.debug_bounds("detail-changed").is_some());
    let retry = bounded(&r, at_revision(2, 1));
    more::click(cx, "inbox-selected-row");
    idle(&r, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == 1 && c.approval(cx).is_some())
    );
}

#[gpui::test]
fn matching_detail_waits_for_the_open_editor(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_input(KEPT);
    let original = r.card(cx);
    let reads = bounded(&r, at_revision(2, 1));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    let retry = bounded(&r, at_revision(2, 2));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert_eq!(r.card(cx), original);
    assert!(original.read_with(cx, |c, cx| {
        c.editing()
            && c.approval(cx).is_none()
            && c.edited_payload(cx).unwrap()["comment"]
                .as_str()
                .unwrap()
                .ends_with(KEPT)
    }));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    assert!(r.sent("proposals.edit_and_approve").is_empty());
    cx.simulate_keystrokes("escape");
    assert!(
        r.card(cx)
            .read_with(cx, |c, _| c.revision() == 2 && !c.editing())
    );
    assert!(r.sent("proposals.save_draft").is_empty());
}

#[gpui::test]
fn the_wrong_id_is_never_cached_or_shown(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let reads = bounded(&r, at_revision(3, 1));
    click_row(2, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(cached(&r, 3, cx), 0);
    assert!(
        r.inbox(cx)
            .read_with(cx, |i, _| i.failed.is_some() && i.shown_card().is_none())
    );
    let retry = bounded(&r, at_revision(2, 1));
    more::click(cx, "inbox-selected-row");
    idle(&r, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.id == id(2))
    );
}

#[gpui::test]
fn filtered_mismatch_waits_for_explicit_refresh(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut p = at_revision(2, 2);
    p.brief.state = serde_json::from_value(
        golden("methods/proposals.list.json")["response"]["result"]["rows"][0]["state"].clone(),
    )
    .unwrap();
    p.brief.needs_you = false;
    r.fake.answer_with(
        "proposals.list",
        Response::ok(0, &json!({"rows":[p.brief]})).unwrap(),
    );
    let mut ahead = p.clone();
    if let What::Action(a) = &mut ahead.brief.what {
        a.revision = 3;
    }
    let reads = bounded(&r, ahead);
    let choose = |cx: &mut VisualTestContext| {
        more::click(cx, "inbox-filter");
        more::click(cx, "filter-deferred");
    };
    choose(cx);
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, _| v.failed.is_some())
    });
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(v.read_with(cx, |v, _| v.shown_card().is_none()));
    let retry = bounded(&r, p);
    choose(cx);
    shows(&r, 2, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert_eq!(cached(&r, 2, cx), 0);
}

#[gpui::test]
fn a_fresh_snapshot_releases_a_mismatch_without_an_extra_push(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    let reads = bounded(&r, at_revision(2, 3));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let retry = bounded(&r, at_revision(2, 1));
    r.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    assert_eq!(retry.load(Ordering::SeqCst), 0);
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    idle(&r, cx);
    assert_eq!(retry.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == 1 && c.approval(cx).is_some())
    );
}

#[gpui::test]
fn a_late_revision_cannot_replace_a_newer_row(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    let before = r.sent(GET).len();
    r.fake.silence(GET);
    r.hold.store(true, Ordering::SeqCst);
    r.push_row(at_revision(2, 2).brief, cx);
    assert!(r.fake.wait_for(GET, before + 1));
    let old = r.sent(GET).pop().unwrap();
    let third = bounded(&r, at_revision(2, 3));
    r.fake.speak(GET);
    r.push_row(at_revision(2, 3).brief, cx);
    idle(&r, cx);
    assert_eq!(third.load(Ordering::SeqCst), 1);
    r.fake
        .send(&encode_line(&Response::ok(old.id, &at_revision(2, 2)).unwrap()).unwrap())
        .unwrap();
    r.push_row(r.row(1, cx).unwrap(), cx);
    idle(&r, cx);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == 3 && c.approval(cx).is_some())
    );
    assert!(
        !r.inbox(cx)
            .read_with(cx, |v, _| v.cache.contains_key(&(id(2), 2)))
    );
    assert_eq!(third.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn a_late_read_for_a_different_selection_cannot_hide_a_row_change(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    let before = r.sent(GET).len();
    r.fake.silence(GET);
    r.hold.store(true, Ordering::SeqCst);
    click_row(1, cx);
    assert!(r.fake.wait_for(GET, before + 1));
    let old = r.sent(GET).pop().unwrap();
    r.push_row(at_revision(2, 2).brief, cx);
    let reads = bounded(&r, at_revision(2, 2));
    r.fake.speak(GET);
    click_row(2, cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    r.fake
        .send(&encode_line(&Response::ok(old.id, &at_revision(1, 1)).unwrap()).unwrap())
        .unwrap();
    r.push_row(r.row(1, cx).unwrap(), cx);
    idle(&r, cx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.proposal().brief.id == id(2)
                && c.revision() == 2
                && c.approval(cx).is_some())
    );
}

#[gpui::test]
fn cancelling_an_edit_reveals_the_matching_refresh(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_input(KEPT);
    let reads = bounded(&r, at_revision(2, 2));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
    more::click(cx, "cancel-edit");
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == 2 && c.approval(cx).is_some())
    );
    assert!(r.sent("proposals.save_draft").is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn a_matching_read_waits_for_the_current_call_to_finish(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |_| {}, cx);
    let card = r.card(cx);
    card.update(cx, |c, cx| c.set_busy(true, cx));
    let reads = bounded(&r, at_revision(2, 2));
    r.push_row(at_revision(2, 2).brief, cx);
    idle(&r, cx);
    assert_eq!(r.card(cx), card);
    assert!(card.read_with(cx, |c, cx| c.outdated() && c.approval(cx).is_none()));
    card.update(cx, |c, cx| c.set_busy(false, cx));
    assert!(
        r.card(cx)
            .read_with(cx, |c, cx| c.revision() == 2 && c.approval(cx).is_some())
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}
